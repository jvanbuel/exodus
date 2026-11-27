//! Automations that move a project away from a vendor.
//!
//! Every automation first produces an [`Outcome`] — a list of [`Change`]s plus
//! manual notes. Nothing touches disk or runs until [`apply`] is called.

mod apps;
mod dns;
mod email;
mod env;
mod forge;
mod storage;
mod terraform;
mod web;
mod zone;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context as _, Result};
use similar::{ChangeTag, TextDiff};

use crate::catalog::{Alternative, Catalog, Vendor};
use crate::scan::{self, Report};
use crate::state::State;

pub(crate) use terraform::parse_terraform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Create or overwrite a file.
    Write,
    /// Rewrite an existing file.
    Modify,
    /// Run an external command.
    Command,
}

#[derive(Debug, Clone)]
pub struct Change {
    pub kind: ChangeKind,
    /// Relative to the project root (Write/Modify).
    pub path: String,
    pub content: String,
    pub original: Option<String>,
    pub cmd: Vec<String>,
    pub summary: String,
    pub executable: bool,
}

impl Change {
    pub fn write(
        path: impl Into<String>,
        content: impl Into<String>,
        summary: impl Into<String>,
    ) -> Change {
        Change {
            kind: ChangeKind::Write,
            path: path.into(),
            content: content.into(),
            original: None,
            cmd: vec![],
            summary: summary.into(),
            executable: false,
        }
    }
    pub fn modify(
        path: impl Into<String>,
        original: String,
        content: String,
        summary: impl Into<String>,
    ) -> Change {
        Change {
            kind: ChangeKind::Modify,
            original: Some(original),
            ..Change::write(path, content, summary)
        }
    }
    pub fn command(cmd: &[&str], summary: impl Into<String>) -> Change {
        Change {
            kind: ChangeKind::Command,
            cmd: cmd.iter().map(|s| s.to_string()).collect(),
            ..Change::write("", "", summary)
        }
    }
    pub fn executable(mut self) -> Change {
        self.executable = true;
        self
    }

    pub fn describe(&self) -> String {
        match self.kind {
            ChangeKind::Command => format!("run    {}", shell_join(&self.cmd)),
            ChangeKind::Modify => format!("modify {}", self.path),
            ChangeKind::Write => format!("write  {}", self.path),
        }
    }
}

/// The result of planning an automation.
#[derive(Debug, Default)]
pub struct Outcome {
    pub changes: Vec<Change>,
    /// Things the user has to do or check manually.
    pub notes: Vec<String>,
}

/// Input to an automation.
pub struct Context<'a> {
    pub root: &'a Path,
    pub cat: &'static Catalog,
    pub report: Option<&'a Report>,
    pub state: Option<&'a State>,
    /// Vendor/alternative being migrated. Some automations accept no vendor
    /// and act on every applicable vendor in the report.
    pub vendor: Option<&'static Vendor>,
    pub alt: Option<&'static Alternative>,
    pub params: HashMap<String, String>,
}

impl<'a> Context<'a> {
    pub fn param(&self, name: &str, default: &str) -> String {
        self.params
            .get(name)
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| default.to_string())
    }

    /// The alternative chosen for `v`: explicit, then saved state, then first suggestion.
    pub fn alt_for(&self, v: &Vendor) -> Option<&'static Alternative> {
        if let (Some(cv), Some(a)) = (self.vendor, self.alt) {
            if cv.id == v.id {
                return Some(a);
            }
        }
        if let Some(saved) = self.state.and_then(|s| s.get(&v.id).alternative) {
            if let Some(a) = self.cat.alternative(&saved) {
                return Some(a);
            }
        }
        self.cat.alternatives_for(v).first().copied()
    }

    /// Alternative for the context vendor.
    pub fn target(&self) -> Option<&'static Alternative> {
        self.alt
            .or_else(|| self.vendor.and_then(|v| self.alt_for(v)))
    }

    pub fn require_vendor(&self, hint: &str) -> Result<&'static Vendor> {
        match self.vendor {
            Some(v) => Ok(v),
            None => bail!("--vendor is required ({hint})"),
        }
    }
}

pub struct ParamSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub default: &'static str,
}

pub struct Automation {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub params: &'static [ParamSpec],
    /// `--vendor` is mandatory.
    pub needs_vendor: bool,
    pub plan: fn(&Context) -> Result<Outcome>,
}

/// All registered automations, sorted by id.
pub fn all() -> &'static [&'static Automation] {
    static ALL: [&Automation; 9] = [
        &web::ANALYTICS,
        &web::FONTS,
        &dns::DNS,
        &env::ENV,
        &forge::FORGE,
        &email::IMAP,
        &apps::INSTALL,
        &storage::RCLONE,
        &terraform::TERRAFORM,
    ];
    &ALL
}

pub fn get(id: &str) -> Option<&'static Automation> {
    all().iter().copied().find(|a| a.id == id)
}

/// Execute changes. Command output goes to the inherited stdio.
pub fn apply(root: &Path, changes: &[Change], out: &mut dyn Write) -> Result<()> {
    for c in changes {
        writeln!(out, "→ {}", c.describe())?;
        match c.kind {
            ChangeKind::Write | ChangeKind::Modify => {
                let p = root.join(&c.path);
                if let Some(d) = p.parent() {
                    fs::create_dir_all(d)?;
                }
                fs::write(&p, &c.content).with_context(|| format!("writing {}", p.display()))?;
                #[cfg(unix)]
                if c.executable {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&p, fs::Permissions::from_mode(0o755))?;
                }
            }
            ChangeKind::Command => {
                out.flush()?;
                let status = Command::new(&c.cmd[0])
                    .args(&c.cmd[1..])
                    .current_dir(root)
                    .status()
                    .with_context(|| format!("running {}", c.cmd[0]))?;
                if !status.success() {
                    bail!("{} failed ({status})", shell_join(&c.cmd));
                }
            }
        }
    }
    Ok(())
}

/// Render a dry-run description with diffs.
pub fn preview(o: &Outcome) -> String {
    let mut b = String::new();
    if o.changes.is_empty() {
        b.push_str("No changes needed.\n");
    }
    for c in &o.changes {
        b.push_str(&c.describe());
        if !c.summary.is_empty() {
            let _ = write!(b, "  # {}", c.summary);
        }
        b.push('\n');
        match c.kind {
            ChangeKind::Modify => {
                b.push_str(&diff(c.original.as_deref().unwrap_or(""), &c.content, 2))
            }
            ChangeKind::Write => b.push_str(&indent_preview(&c.content, 12)),
            ChangeKind::Command => {}
        }
    }
    if !o.notes.is_empty() {
        b.push_str("\nManual follow-up:\n");
        for n in &o.notes {
            let _ = writeln!(b, "  • {n}");
        }
    }
    b
}

fn indent_preview(s: &str, max: usize) -> String {
    let lines: Vec<&str> = s.trim_end_matches('\n').lines().collect();
    let mut b = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i == max {
            let _ = writeln!(b, "    │ … ({} more lines)", lines.len() - max);
            break;
        }
        let _ = writeln!(b, "    │ {l}");
    }
    b
}

/// Compact line diff with `context` lines around each change.
pub fn diff(a: &str, b: &str, context: usize) -> String {
    let d = TextDiff::from_lines(a, b);
    let mut out = String::new();
    for (gi, group) in d.grouped_ops(context).iter().enumerate() {
        if gi > 0 {
            out.push_str("    ┆\n");
        }
        for op in group {
            for ch in d.iter_changes(op) {
                let sign = match ch.tag() {
                    ChangeTag::Delete => '-',
                    ChangeTag::Insert => '+',
                    ChangeTag::Equal => ' ',
                };
                let mut line = ch.value().trim_end_matches(['\n', '\r']).to_string();
                if line.chars().count() > 160 {
                    line = line.chars().take(157).collect::<String>() + "...";
                }
                let _ = writeln!(out, "    {sign} {line}");
            }
        }
    }
    out
}

/// Visit every inspected text file under root, optionally filtered by extension.
pub(crate) fn walk_text(root: &Path, exts: Option<&[&str]>, f: &mut dyn FnMut(&str, String)) {
    scan::walk(root, &mut |e| match e {
        scan::Entry::Dir { name, .. } => name != ".git" && !scan::SKIP_DIRS.contains(&name),
        scan::Entry::File {
            rel,
            path,
            name,
            size,
        } => {
            if size > 2 << 20 || !scan::is_text_file(name) {
                return true;
            }
            if let Some(exts) = exts {
                let ext = Path::new(name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !exts.contains(&ext.as_str()) {
                    return true;
                }
            }
            if let Ok(data) = fs::read(path) {
                if !data.contains(&0) {
                    f(rel, String::from_utf8_lossy(&data).into_owned());
                }
            }
            true
        }
    })
}

pub(crate) fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.is_empty() || a.contains(|c: char| " \t\"'$`\\|&;<>()*?".contains(c)) {
                format!("'{}'", a.replace('\'', r"'\''"))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where generated artefacts of an automation go (relative path).
pub(crate) fn out_dir(id: &str) -> String {
    format!(".exodus/{id}")
}

pub(crate) const WEB_EXTS: &[&str] = &[
    "html", "htm", "css", "scss", "sass", "less", "js", "mjs", "cjs", "ts", "tsx", "jsx", "vue",
    "svelte", "astro", "php", "twig", "erb", "ejs", "hbs", "njk", "liquid",
];

#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use crate::catalog::catalog;
    use std::path::PathBuf;

    pub fn copy_sample() -> tempfile::TempDir {
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/sample-stack");
        let dst = tempfile::tempdir().unwrap();
        fn rec(src: &Path, dst: &Path) {
            fs::create_dir_all(dst).unwrap();
            for e in fs::read_dir(src).unwrap().flatten() {
                let t = dst.join(e.file_name());
                if e.file_type().unwrap().is_dir() {
                    rec(&e.path(), &t);
                } else {
                    fs::copy(e.path(), t).unwrap();
                }
            }
        }
        rec(&src, dst.path());
        dst
    }

    pub fn run(
        id: &str,
        root: &Path,
        vendor: &str,
        alt: &str,
        params: &[(&str, &str)],
    ) -> Result<Outcome> {
        let cat = catalog();
        let rep = scan::run(&scan::Options::project(root)).unwrap();
        let st = State::load(root).unwrap();
        let ctx = Context {
            root,
            cat,
            report: Some(&rep),
            state: Some(&st),
            vendor: cat.vendor(vendor),
            alt: cat.alternative(alt),
            params: params
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        };
        (get(id).unwrap().plan)(&ctx)
    }

    pub fn apply_quiet(root: &Path, o: &Outcome) {
        apply(root, &o.changes, &mut std::io::sink()).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::catalog;

    #[test]
    fn diff_shows_changes_with_context() {
        let d = diff("a\nb\nc\nd\ne\nf\ng\n", "a\nb\nc\nX\ne\nf\ng\n", 1);
        assert!(
            d.contains("- d") && d.contains("+ X") && !d.contains("  a"),
            "{d}"
        );
    }

    #[test]
    fn every_catalog_automation_exists() {
        for v in &catalog().vendors {
            for a in &v.automations {
                assert!(
                    get(a).is_some(),
                    "vendor {} references unknown automation {a}",
                    v.id
                );
            }
        }
    }
}
