//! Install European desktop apps with the platform package manager.

use std::collections::BTreeSet;

use anyhow::Result;

use super::{Automation, Change, Context, Outcome, ParamSpec};
use crate::catalog::{Alternative, Vendor};
use crate::scan::{installed_apps, Kind};

pub static INSTALL: Automation = Automation {
    id: "install-apps",
    title: "Install European desktop apps",
    description: "Installs the chosen alternatives for detected desktop apps with Homebrew (macOS), Flatpak (Linux) or winget (Windows). Without --vendor it covers every detected app.",
    params: &[ParamSpec { name: "manager", description: "force a package manager: brew, flatpak or winget", default: "" }],
    needs_vendor: false,
    plan: plan_install,
};

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p)
            .any(|d| d.join(bin).is_file() || d.join(format!("{bin}.exe")).is_file())
    })
}

/// Preferred package manager on this OS.
pub fn detect_package_manager() -> &'static str {
    let order: &[&'static str] = if cfg!(target_os = "macos") {
        &["brew"]
    } else if cfg!(windows) {
        &["winget"]
    } else {
        &["flatpak", "brew"]
    };
    order
        .iter()
        .copied()
        .find(|m| on_path(m))
        .unwrap_or(order[0])
}

/// Install command for an alternative, if it is installable with `manager`.
pub fn install_command(manager: &str, a: &Alternative) -> Option<Vec<String>> {
    let id = a.install.get(manager)?;
    let mut cmd: Vec<String> = match manager {
        "brew" => vec!["brew".into(), "install".into()],
        "flatpak" => vec![
            "flatpak".into(),
            "install".into(),
            "-y".into(),
            "flathub".into(),
        ],
        "winget" => vec![
            "winget".into(),
            "install".into(),
            "-e".into(),
            "--id".into(),
        ],
        _ => return None,
    };
    cmd.extend(id.split_whitespace().map(String::from));
    Some(cmd)
}

fn plan_install(ctx: &Context) -> Result<Outcome> {
    let mgr = ctx.param("manager", detect_package_manager());
    let vendors: Vec<&Vendor> = match (ctx.vendor, ctx.report) {
        (Some(v), _) => vec![v],
        (None, Some(rep)) => rep
            .hits
            .iter()
            .filter(|h| h.evidence.iter().any(|e| e.kind == Kind::App))
            .filter_map(|h| ctx.cat.vendor(&h.vendor))
            .filter(|v| v.automations.iter().any(|a| a == "install-apps"))
            .collect(),
        _ => vec![],
    };
    let mut o = Outcome::default();
    if vendors.is_empty() {
        o.notes.push("No installed US desktop apps detected (run `exodus scan --system`) and no --vendor given.".into());
        return Ok(o);
    }
    let installed = installed_apps();
    let mut seen = BTreeSet::new();
    for v in vendors {
        let Some(mut alt) = ctx.alt_for(v) else {
            continue;
        };
        let mut cmd = install_command(&mgr, alt);
        if cmd.is_none() && ctx.alt.is_none() {
            // Fall back to another installable alternative.
            if let Some((o2, c)) = ctx
                .cat
                .alternatives_for(v)
                .into_iter()
                .find_map(|a| install_command(&mgr, a).map(|c| (a, c)))
            {
                o.notes.push(format!(
                    "{}: {} is not installable via {mgr}; using {} instead.",
                    v.name, alt.name, o2.name
                ));
                alt = o2;
                cmd = Some(c);
            }
        }
        let Some(cmd) = cmd else {
            o.notes.push(format!(
                "{}: install {} manually from {}",
                v.name, alt.name, alt.url
            ));
            continue;
        };
        if !seen.insert(alt.id.clone()) {
            continue;
        }
        if installed.contains_key(&alt.name.to_lowercase()) {
            o.notes
                .push(format!("{} already appears to be installed.", alt.name));
            continue;
        }
        let cmd_ref: Vec<&str> = cmd.iter().map(String::as_str).collect();
        o.changes.push(Change::command(
            &cmd_ref,
            format!("replace {} with {}", v.name, alt.name),
        ));
        if v.steps.len() > 1 {
            o.notes.push(format!(
                "{} → {}: {}",
                v.name,
                alt.name,
                v.steps[1..].join(" ")
            ));
        }
    }
    if !o.changes.is_empty() && !on_path(&mgr) {
        o.notes.push(format!("{mgr} was not found on PATH — install it first or pass --set manager=<brew|flatpak|winget>."));
    }
    o.notes
        .push("Uninstall the US apps once you have moved your data over.".into());
    Ok(o)
}
