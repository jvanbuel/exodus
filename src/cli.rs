//! Command-line interface.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use console::style;

use crate::catalog::{catalog, Catalog, Vendor};
use crate::migrate::{self, Automation, Context};
use crate::plan::{phase_title, Plan};
use crate::scan::{self, Report};
use crate::state::{State, Status};
use crate::tui;

const ABOUT: &str = "Plan and automate your exodus from US vendors to European alternatives";
const LONG_ABOUT: &str =
    "exodus analyses your local software stack — dependencies, infrastructure code, \
containers, CI, web snippets, installed apps and DNS — finds US vendors, proposes European \
alternatives and a phased migration path, and automates as much of the move as it can.

Run without a subcommand to open the interactive TUI.";

#[derive(Parser)]
#[command(name = "exodus", version, about = ABOUT, long_about = LONG_ABOUT, args_conflicts_with_subcommands = true)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
    #[command(flatten)]
    scan: ScanArgs,
}

#[derive(Args, Clone, Default)]
struct ScanArgs {
    /// Project directory [default: .]
    path: Option<PathBuf>,
    /// Also scan installed desktop apps and cloud CLI configs in your home directory
    #[arg(long)]
    system: bool,
    /// Check the MX/NS records of a domain (repeatable)
    #[arg(long = "domain", value_name = "DOMAIN")]
    domains: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Md,
    Json,
}

#[derive(Subcommand)]
enum Cmd {
    /// Detect US vendors in a project (and optionally your machine and domains)
    Scan {
        #[command(flatten)]
        scan: ScanArgs,
        /// Output JSON
        #[arg(long)]
        json: bool,
        /// Show all evidence
        #[arg(short, long)]
        verbose: bool,
    },
    /// Generate a phased migration plan
    Plan {
        #[command(flatten)]
        scan: ScanArgs,
        /// Write to a file instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(short, long, value_enum, default_value = "md")]
        format: Format,
    },
    /// Browse the catalogue of US vendors and their European alternatives
    #[command(visible_aliases = ["alts", "catalog"])]
    Alternatives {
        /// Vendor id, category or search term
        query: Option<String>,
    },
    /// Run a migration automation (dry run unless --apply)
    #[command(after_help = "Examples:
  exodus migrate list
  exodus migrate bunny-fonts
  exodus migrate forge-migrate --to codeberg --apply
  exodus migrate env-endpoints --vendor openai --to mistral
  exodus migrate terraform-scaffold --vendor aws --to scaleway
  exodus migrate rclone-s3 --vendor aws --to hetzner --set buckets=a,b
  exodus migrate install-apps")]
    Migrate {
        /// Automation id, or `list`
        automation: String,
        /// Project directory [default: .]
        path: Option<PathBuf>,
        /// Vendor to migrate away from
        #[arg(long)]
        vendor: Option<String>,
        /// Alternative to migrate to (default: saved choice or first suggestion)
        #[arg(long)]
        to: Option<String>,
        /// Automation parameter key=value (repeatable)
        #[arg(long = "set", value_name = "KEY=VALUE")]
        sets: Vec<String>,
        /// Execute the changes
        #[arg(long)]
        apply: bool,
        /// Do not ask for confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Record which alternative you will migrate to
    Choose {
        vendor: String,
        alternative: String,
        path: Option<PathBuf>,
    },
    /// Update the migration status of a vendor (todo, in-progress, done, skipped)
    Mark {
        vendor: String,
        status: Status,
        path: Option<PathBuf>,
    },
    /// Show migration progress
    Status {
        #[command(flatten)]
        scan: ScanArgs,
    },
    /// Open the interactive terminal UI
    Tui {
        #[command(flatten)]
        scan: ScanArgs,
    },
}

fn root(path: &Option<PathBuf>) -> Result<PathBuf> {
    let p = path.clone().unwrap_or_else(|| PathBuf::from("."));
    let abs = std::fs::canonicalize(&p).with_context(|| format!("{}", p.display()))?;
    if !abs.is_dir() {
        bail!("{} is not a directory", abs.display());
    }
    Ok(abs)
}

fn do_scan(root: &Path, a: &ScanArgs) -> Result<Report> {
    scan::run(&scan::Options {
        root: Some(root.to_path_buf()),
        system: a.system,
        domains: a.domains.clone(),
        ..Default::default()
    })
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        None => {
            let r = root(&cli.scan.path)?;
            tui::run(tui::Options {
                root: r,
                system: cli.scan.system,
                domains: cli.scan.domains,
            })
        }
        Some(Cmd::Tui { scan }) => {
            let r = root(&scan.path)?;
            tui::run(tui::Options {
                root: r,
                system: scan.system,
                domains: scan.domains,
            })
        }
        Some(Cmd::Scan {
            scan,
            json,
            verbose,
        }) => {
            let rep = do_scan(&root(&scan.path)?, &scan)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rep)?);
            } else {
                print_report(&rep, verbose);
            }
            Ok(())
        }
        Some(Cmd::Plan {
            scan,
            output,
            format,
        }) => {
            let r = root(&scan.path)?;
            let rep = do_scan(&r, &scan)?;
            let st = State::load(&r)?;
            let p = Plan::build(catalog(), &rep, &st);
            let data = match format {
                Format::Json => serde_json::to_string_pretty(&p)? + "\n",
                Format::Md => p.markdown(catalog()),
            };
            match output {
                Some(o) if o.as_os_str() != "-" => {
                    std::fs::write(&o, data)?;
                    eprintln!("{} wrote {}", style("✓").green(), o.display());
                }
                _ => print!("{data}"),
            }
            Ok(())
        }
        Some(Cmd::Alternatives { query }) => alternatives(query.as_deref().unwrap_or("")),
        Some(Cmd::Migrate {
            automation,
            path,
            vendor,
            to,
            sets,
            apply,
            yes,
        }) => migrate_cmd(
            &automation,
            &path,
            vendor.as_deref(),
            to.as_deref(),
            &sets,
            apply,
            yes,
        ),
        Some(Cmd::Choose {
            vendor,
            alternative,
            path,
        }) => {
            let cat = catalog();
            let v = cat
                .vendor(&vendor)
                .ok_or_else(|| anyhow!("unknown vendor {vendor:?}"))?;
            let a = cat
                .alternative(&alternative)
                .ok_or_else(|| anyhow!("unknown alternative {alternative:?}"))?;
            let mut st = State::load(&root(&path)?)?;
            st.set_alternative(&v.id, &a.id);
            st.save()?;
            println!("{} {} → {}", style("✓").green(), v.name, a.name);
            Ok(())
        }
        Some(Cmd::Mark {
            vendor,
            status,
            path,
        }) => {
            if catalog().vendor(&vendor).is_none() {
                bail!("unknown vendor {vendor:?}");
            }
            let mut st = State::load(&root(&path)?)?;
            st.set_status(&vendor, status);
            st.save()?;
            println!("{} {vendor} is now {status}", style("✓").green());
            Ok(())
        }
        Some(Cmd::Status { scan }) => status(&scan),
    }
}

fn print_report(rep: &Report, verbose: bool) {
    let cat = catalog();
    println!(
        "{} {}  {}\n",
        style("exodus scan").yellow().bold(),
        rep.root,
        style(format!("({} files)", rep.files_scanned)).dim()
    );
    if rep.hits.is_empty() {
        println!("{}", style("✓ No US vendors detected.").green());
        if !rep.system {
            println!("{}", style("  Tip: add --system to inspect installed apps, --domain example.com for email/DNS.").dim());
        }
        return;
    }
    let mut phase = 0;
    for h in &rep.hits {
        let Some(v) = cat.vendor(&h.vendor) else {
            continue;
        };
        let ph = cat.phase(v);
        if ph != phase {
            phase = ph;
            println!(
                "{}",
                style(format!("Phase {ph} — {}", phase_title(ph)))
                    .bold()
                    .underlined()
            );
        }
        let mut alts: Vec<&str> = cat
            .alternatives_for(v)
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        if alts.len() > 3 {
            alts.truncate(3);
            alts.push("…");
        }
        println!(
            "  {} {} {}",
            style(&v.name).bold(),
            style(format!("[{}]", v.difficulty)).dim(),
            style(format!("→ {}", alts.join(", "))).cyan()
        );
        let limit = if verbose { usize::MAX } else { 3 };
        for (i, e) in h.evidence.iter().enumerate() {
            if i == limit {
                println!(
                    "      {}",
                    style(format!("… {} more (use -v)", h.count - limit)).dim()
                );
                break;
            }
            let loc = e.location();
            let loc = if loc.is_empty() {
                String::new()
            } else {
                style(format!("  {loc}")).dim().to_string()
            };
            println!("      • {}{loc}", e.detail);
        }
    }
    println!(
        "\n{} US vendor(s) found. Next: {} or {}",
        rep.hits.len(),
        style("exodus plan").bold(),
        style("exodus").bold()
    );
    for w in &rep.warnings {
        println!("{}", style(format!("! {w}")).yellow());
    }
}

fn alternatives(q: &str) -> Result<()> {
    let cat = catalog();
    if let Some(v) = cat.vendor(q) {
        print_vendor(cat, v);
        return Ok(());
    }
    let vs = cat.search(q);
    match vs.len() {
        0 => bail!("nothing matches {q:?}"),
        1 => print_vendor(cat, vs[0]),
        _ => {
            let mut cur = "";
            for v in &vs {
                if v.category != cur {
                    cur = &v.category;
                    println!("\n{}", style(&cat.category(cur).name).bold().underlined());
                }
                let alts: Vec<String> = cat
                    .alternatives_for(v)
                    .iter()
                    .map(|a| format!("{} ({})", a.name, a.country))
                    .collect();
                println!(
                    "  {:<22} {} {}",
                    style(&v.id).bold(),
                    style(&v.name).dim(),
                    style(format!("→ {}", alts.join(", "))).cyan()
                );
            }
            println!(
                "\n{} vendors, {} alternatives. Details: exodus alternatives <vendor>",
                vs.len(),
                cat.alternatives.len()
            );
        }
    }
    Ok(())
}

fn print_vendor(cat: &Catalog, v: &Vendor) {
    println!(
        "{} {}",
        style(&v.name).yellow().bold(),
        style(format!(
            "({} · {} · difficulty {})",
            v.country,
            cat.category(&v.category).name,
            v.difficulty
        ))
        .dim()
    );
    if !v.notes.is_empty() {
        println!("{}", style(&v.notes).dim());
    }
    println!("\nEuropean alternatives:");
    for a in cat.alternatives_for(v) {
        let mut tags = vec![a.tag()];
        if a.open_source {
            tags.push("open source".into());
        }
        if a.self_hostable {
            tags.push("self-hostable".into());
        }
        println!(
            "  {} {} {}\n    {}\n    {}",
            style(&a.name).cyan(),
            style(format!("[{}]", a.id)).dim(),
            style(tags.join(", ")).dim(),
            a.description,
            style(&a.url).dim()
        );
    }
    if !v.steps.is_empty() {
        println!("\nMigration steps:");
        for (i, s) in v.steps.iter().enumerate() {
            println!("  {}. {s}", i + 1);
        }
    }
    let autos: Vec<&Automation> = v
        .automations
        .iter()
        .filter_map(|a| migrate::get(a))
        .collect();
    if !autos.is_empty() {
        println!("\nAutomations:");
        for a in autos {
            println!(
                "  {} — {}\n    exodus migrate {} --vendor {} --to <alternative>",
                style(a.id).bold(),
                a.title,
                a.id,
                v.id
            );
        }
    }
}

fn migrate_cmd(
    id: &str,
    path: &Option<PathBuf>,
    vendor: Option<&str>,
    to: Option<&str>,
    sets: &[String],
    apply: bool,
    yes: bool,
) -> Result<()> {
    if id == "list" {
        for a in migrate::all() {
            println!("{} — {}\n  {}", style(a.id).bold(), a.title, a.description);
            for p in a.params {
                let def = if p.default.is_empty() {
                    String::new()
                } else {
                    format!(" (default {})", p.default)
                };
                println!(
                    "  {}",
                    style(format!("--set {}=…  {}{def}", p.name, p.description)).dim()
                );
            }
            println!();
        }
        return Ok(());
    }
    let auto = migrate::get(id)
        .ok_or_else(|| anyhow!("unknown automation {id:?} (see: exodus migrate list)"))?;
    let dir = root(path)?;
    let params: HashMap<String, String> = sets
        .iter()
        .map(|s| {
            s.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .ok_or_else(|| anyhow!("--set expects key=value, got {s:?}"))
        })
        .collect::<Result<_>>()?;
    let cat = catalog();
    let mut st = State::load(&dir)?;
    let rep = scan::run(&scan::Options {
        system: auto.id == "install-apps",
        ..scan::Options::project(&dir)
    })?;

    let vendor = match vendor {
        Some(v) => Some(
            cat.vendor(v)
                .ok_or_else(|| anyhow!("unknown vendor {v:?} (see: exodus alternatives)"))?,
        ),
        None => {
            // Infer: the single detected vendor offering this automation.
            let mut cands: Vec<&str> = rep
                .hits
                .iter()
                .filter_map(|h| cat.vendor(&h.vendor))
                .filter(|v| v.automations.iter().any(|a| a == auto.id))
                .map(|v| v.id.as_str())
                .collect();
            cands.sort();
            match cands.len() {
                1 if auto.id != "install-apps" => cat.vendor(cands[0]),
                0 if auto.needs_vendor => {
                    bail!("--vendor is required: no detected vendor uses {}", auto.id)
                }
                _ if auto.needs_vendor => bail!(
                    "--vendor is required; detected candidates: {}",
                    cands.join(", ")
                ),
                _ => None,
            }
        }
    };
    let alt = match to {
        Some(t) => Some(
            cat.alternative(t)
                .ok_or_else(|| anyhow!("unknown alternative {t:?}"))?,
        ),
        None => None,
    };
    let ctx = Context {
        root: &dir,
        cat,
        report: Some(&rep),
        state: Some(&st),
        vendor,
        alt,
        params,
    };
    let alt = ctx.target();
    let outcome = (auto.plan)(&ctx)?;

    let mut title = auto.title.to_string();
    if let (Some(v), Some(a)) = (vendor, alt) {
        if !title.contains(&a.name) {
            title += &format!(" ({} → {})", v.name, a.name);
        }
    }
    println!(
        "{}\n\n{}",
        style(title).yellow().bold(),
        migrate::preview(&outcome)
    );
    if outcome.changes.is_empty() {
        return Ok(());
    }
    if !apply {
        println!(
            "\n{}",
            style("Dry run — nothing changed. Re-run with --apply to execute.").yellow()
        );
        return Ok(());
    }
    if !yes && !confirm(&format!("Apply {} change(s)?", outcome.changes.len()))? {
        println!("Aborted.");
        return Ok(());
    }
    migrate::apply(&dir, &outcome.changes, &mut io::stdout())?;
    if let Some(v) = vendor {
        if let Some(a) = alt {
            st.set_alternative(&v.id, &a.id);
        }
        if st.get(&v.id).status == Status::Todo {
            st.set_status(&v.id, Status::InProgress);
        }
        st.save()?;
    }
    println!("{}", style("✓ Done.").green());
    Ok(())
}

fn confirm(q: &str) -> Result<bool> {
    print!("{q} [y/N] ");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}

fn status(a: &ScanArgs) -> Result<()> {
    let dir = root(&a.path)?;
    let rep = do_scan(&dir, a)?;
    let st = State::load(&dir)?;
    let p = Plan::build(catalog(), &rep, &st);
    let (done, total) = p.progress();
    println!(
        "{} {}\n",
        style("Sovereignty progress").yellow().bold(),
        progress_bar(done, total, 30)
    );
    for it in p.items() {
        let mut mark = match it.status {
            Status::Todo => "○".to_string(),
            Status::InProgress => style("◐").yellow().to_string(),
            Status::Done => style("●").green().to_string(),
            Status::Skipped => style("⊘").dim().to_string(),
        };
        let mut extra = String::new();
        if it.gone {
            mark = style("●").green().to_string();
            if it.status != Status::Done {
                extra = format!(
                    "{}{}",
                    style("  no longer detected").green(),
                    style(format!(" — exodus mark {} done", it.vendor_id)).dim()
                );
            }
        }
        let alt = it.alternative.map(|a| a.name.as_str()).unwrap_or("—");
        println!(
            "  {mark} {:<34} {}{extra}",
            it.vendor_name,
            style(format!("→ {alt}")).cyan()
        );
    }
    Ok(())
}

pub fn progress_bar(done: usize, total: usize, width: usize) -> String {
    if total == 0 {
        return style("nothing to migrate").green().to_string();
    }
    let filled = done * width / total;
    format!(
        "{}{} {done}/{total} ({}%)",
        style("█".repeat(filled)).green(),
        style("░".repeat(width - filled)).dim(),
        done * 100 / total
    )
}
