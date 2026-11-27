//! Move git hosting to Codeberg / Forgejo.

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;
use std::sync::LazyLock;

use anyhow::{bail, Result};
use regex::Regex;

use super::{Automation, Change, Context, Outcome, ParamSpec};
use crate::scan::Kind;

pub static FORGE: Automation = Automation {
    id: "forge-migrate",
    title: "Move git hosting to Codeberg / Forgejo",
    description: "Adds the new forge as a git remote, pushes all branches and tags, and ports GitHub Actions workflows to .forgejo/workflows.",
    params: &[
        ParamSpec { name: "remote", description: "URL of the new repository (derived from origin for Codeberg)", default: "" },
        ParamSpec { name: "remote-name", description: "name of the new git remote", default: "<alternative id>" },
        ParamSpec { name: "push", description: "push branches and tags", default: "true" },
        ParamSpec { name: "workflows", description: "port .github/workflows", default: "true" },
        ParamSpec { name: "runs-on", description: "replace runs-on labels with this runner label (e.g. codeberg-small)", default: "" },
    ],
    needs_vendor: false,
    plan: plan_forge,
};

static REPO_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[a-z+]+://)?(?:[^@/]+@)?([^/:]+)[:/](.+?)(?:\.git)?/?$").unwrap()
});

/// Map a remote URL to the same `owner/repo` on `new_host`, keeping SSH vs HTTPS style.
pub fn derive_remote(origin: &str, new_host: &str) -> Option<String> {
    let origin = origin.trim();
    let c = REPO_PATH.captures(origin)?;
    let path = &c[2];
    if origin.starts_with("git@") || origin.starts_with("ssh://") {
        Some(format!("git@{new_host}:{path}.git"))
    } else {
        Some(format!("https://{new_host}/{path}.git"))
    }
}

/// Remote name → configured URL (raw config, without `insteadOf` rewrites).
fn git_remotes(root: &std::path::Path) -> BTreeMap<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "--get-regexp", r"^remote\..*\.url$"])
        .output();
    let mut remotes = BTreeMap::new();
    if let Ok(out) = out {
        for l in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some((key, url)) = l.trim().split_once(' ') {
                let name = key.trim_start_matches("remote.").trim_end_matches(".url");
                remotes.insert(name.to_string(), url.to_string());
            }
        }
    }
    remotes
}

fn plan_forge(ctx: &Context) -> Result<Outcome> {
    if !ctx.root.join(".git").exists() {
        bail!("{} is not the root of a git repository", ctx.root.display());
    }
    let Some(alt) = ctx.target() else {
        bail!("choose a target with --to codeberg|forgejo")
    };
    let mut o = Outcome::default();
    let remotes = git_remotes(ctx.root);
    let name = ctx.param("remote-name", &alt.id);
    let mut url = ctx.param("remote", "");
    if url.is_empty() && !alt.git_host.is_empty() {
        if let Some(u) = ["origin", "upstream"].iter().find_map(|r| remotes.get(*r)) {
            url = derive_remote(u, &alt.git_host).unwrap_or_default();
        }
    }
    if url.is_empty() {
        bail!(
            "cannot derive the new remote URL; pass --set remote=<url of the {} repository>",
            alt.name
        );
    }
    match remotes.get(&name) {
        Some(existing) if *existing != url => o.notes.push(format!(
            "Remote {name:?} already exists ({existing}); leaving it unchanged."
        )),
        Some(_) => {}
        None => o.changes.push(Change::command(
            &["git", "remote", "add", &name, &url],
            format!("add {} remote", alt.name),
        )),
    }
    if ctx.param("push", "true") == "true" {
        o.changes.push(Change::command(
            &["git", "push", &name, "--all"],
            "push all branches",
        ));
        o.changes.push(Change::command(
            &["git", "push", &name, "--tags"],
            "push tags",
        ));
        if !alt.git_host.is_empty() {
            o.notes.push(format!(
                "Create the empty repository on {} first (or use its \"New migration\" importer to also bring issues, PRs, wiki and releases): https://{}/repo/migrate",
                alt.name, alt.git_host
            ));
        }
    }
    if ctx.param("workflows", "true") == "true" {
        static RUNS_ON: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?m)^(\s*runs-on:\s*).+$").unwrap());
        let runs_on = ctx.param("runs-on", "");
        let mut entries: Vec<_> = fs::read_dir(ctx.root.join(".github/workflows"))
            .map(|rd| rd.flatten().collect())
            .unwrap_or_default();
        entries.sort_by_key(|e| e.file_name());
        let mut ported = 0;
        for e in entries {
            let fname = e.file_name().to_string_lossy().into_owned();
            if !(fname.ends_with(".yml") || fname.ends_with(".yaml")) {
                continue;
            }
            let target = format!(".forgejo/workflows/{fname}");
            if ctx.root.join(&target).exists() {
                continue;
            }
            let Ok(mut body) = fs::read_to_string(e.path()) else {
                continue;
            };
            if !runs_on.is_empty() {
                body = RUNS_ON
                    .replace_all(&body, format!("${{1}}{runs_on}"))
                    .into_owned();
            }
            let header = format!(
                "# Ported from .github/workflows/{fname} by exodus.\n\
                 # Forgejo Actions is largely GitHub Actions compatible; review runner labels,\n\
                 # secrets and any GitHub-specific actions before relying on this workflow.\n"
            );
            if body.contains("github.event.pull_request") || body.contains("actions/github-script")
            {
                o.notes.push(format!("{target}: uses GitHub-specific APIs (github-script / pull_request payload) — verify on Forgejo."));
            }
            o.changes
                .push(Change::write(&target, header + &body, "port workflow"));
            ported += 1;
        }
        if ported > 0 {
            o.notes.push("Enable Actions for the repository in its settings and recreate the repository secrets.".into());
            if runs_on.is_empty() {
                o.notes.push("Runner labels such as ubuntu-latest may not exist on your forge; re-run with --set runs-on=<label> to rewrite them.".into());
            }
        }
    }
    for cfg in [
        ".gitlab-ci.yml",
        "bitbucket-pipelines.yml",
        ".circleci/config.yml",
    ] {
        if ctx.root.join(cfg).exists() {
            o.notes.push(format!(
                "{cfg} must be translated to .forgejo/workflows by hand."
            ));
        }
    }
    if let Some(h) = ctx.report.and_then(|r| r.hit("github")) {
        for e in h.evidence.iter().filter(|e| e.kind == Kind::Image) {
            o.notes.push(format!(
                "Container image on ghcr.io ({}) — push it to the forge's package registry.",
                e.location()
            ));
        }
    }
    o.notes.push(
        "Once everything works, archive the old repository and point its README to the new home."
            .into(),
    );
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;
    use crate::migrate::ChangeKind;

    #[test]
    fn derives_remotes() {
        for (i, w) in [
            (
                "git@github.com:acme/shop.git",
                "git@codeberg.org:acme/shop.git",
            ),
            (
                "https://github.com/acme/shop",
                "https://codeberg.org/acme/shop.git",
            ),
            (
                "https://github.com/acme/shop.git",
                "https://codeberg.org/acme/shop.git",
            ),
        ] {
            assert_eq!(derive_remote(i, "codeberg.org").as_deref(), Some(w));
        }
    }

    #[test]
    fn plans_remote_and_workflows() {
        if Command::new("git").arg("--version").output().is_err() {
            return;
        }
        let dir = copy_sample();
        let root = dir.path();
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "git@github.com:acme/shop.git"],
        ] {
            let ok = Command::new("git")
                .args(args)
                .current_dir(root)
                .env("GIT_CONFIG_GLOBAL", root.join(".no-global-gitconfig"))
                .status()
                .unwrap();
            assert!(ok.success());
        }
        let o = run(
            "forge-migrate",
            root,
            "github",
            "codeberg",
            &[("push", "false")],
        )
        .unwrap();
        assert!(o.changes.iter().any(|c| c.kind == ChangeKind::Command
            && c.cmd.join(" ") == "git remote add codeberg git@codeberg.org:acme/shop.git"));
        assert!(o
            .changes
            .iter()
            .any(|c| c.path == ".forgejo/workflows/ci.yml"));
    }
}
