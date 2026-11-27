//! Machine-level scanning: installed apps and home-directory configs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use super::project::read_text;
use super::{project::line_of, Collector, Evidence, Kind, Matcher};

/// Lowercase application identifiers installed on this machine → where found.
pub fn installed_apps() -> BTreeMap<String, String> {
    let mut apps = BTreeMap::new();
    let home = dirs::home_dir().unwrap_or_default();
    let mut add = |name: &str, where_: &Path| {
        let n = name.trim();
        if !n.is_empty() {
            apps.insert(n.to_lowercase(), where_.display().to_string());
        }
    };
    let list = |dir: &Path| -> Vec<(String, PathBuf, bool)> {
        fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| {
                        (
                            e.file_name().to_string_lossy().into_owned(),
                            e.path(),
                            e.path().is_dir(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    if cfg!(target_os = "macos") {
        for dir in [
            PathBuf::from("/Applications"),
            home.join("Applications"),
            PathBuf::from("/Applications/Utilities"),
        ] {
            for (name, path, _) in list(&dir) {
                if let Some(n) = name.strip_suffix(".app") {
                    add(n, &path);
                }
            }
        }
    } else if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            let Ok(base) = std::env::var(var) else {
                continue;
            };
            let base = PathBuf::from(base);
            let mut dirs = vec![base.clone()];
            if var == "LOCALAPPDATA" {
                dirs.push(base.join("Programs"));
            }
            for d in dirs {
                for (name, path, is_dir) in list(&d) {
                    if is_dir {
                        add(&name, &path);
                    }
                }
            }
        }
    } else {
        let dirs = [
            PathBuf::from("/usr/share/applications"),
            PathBuf::from("/usr/local/share/applications"),
            home.join(".local/share/applications"),
            PathBuf::from("/var/lib/flatpak/exports/share/applications"),
            home.join(".local/share/flatpak/exports/share/applications"),
            PathBuf::from("/var/lib/snapd/desktop/applications"),
        ];
        for d in dirs {
            for (name, path, _) in list(&d) {
                if let Some(id) = name.strip_suffix(".desktop") {
                    add(id, &path);
                    if let Some(n) = fs::read_to_string(&path).ok().and_then(|s| {
                        s.lines()
                            .find_map(|l| l.strip_prefix("Name=").map(String::from))
                    }) {
                        add(&n, &path);
                    }
                }
            }
        }
    }
    apps
}

const HOME_CONTENT_FILES: &[&str] = &[
    ".kube/config",
    ".docker/config.json",
    ".npmrc",
    ".gitconfig",
    ".config/rclone/rclone.conf",
];

pub(crate) fn scan_system(m: &Matcher, col: &mut Collector) -> Vec<String> {
    for (id, where_) in installed_apps() {
        for v in m.apps.get(&id).into_iter().flatten() {
            col.add(
                v,
                Evidence::new(Kind::App, format!("installed app {id}")).in_file(&where_),
            );
        }
    }
    let Some(home) = dirs::home_dir() else {
        return vec!["cannot determine home directory".into()];
    };
    for (p, v) in &m.home {
        let path = home.join(p);
        if path.exists() {
            col.add(
                v,
                Evidence::new(Kind::Home, format!("config ~/{p}"))
                    .in_file(path.display().to_string()),
            );
        }
    }
    for f in HOME_CONTENT_FILES {
        let path = home.join(f);
        let Some(data) = read_text(&path) else {
            continue;
        };
        for (needle, v) in &m.content {
            if let Some(i) = data.find(needle.as_str()) {
                col.add(
                    v,
                    Evidence::new(Kind::Home, format!("~/{f} references {needle}"))
                        .at(path.display().to_string(), line_of(&data, i)),
                );
            }
        }
    }
    vec![]
}
