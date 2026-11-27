//! Persists migration choices and progress in `<root>/.exodus/state.yaml`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    #[default]
    Todo,
    InProgress,
    Done,
    Skipped,
}

impl Status {
    pub const ALL: [Status; 4] = [
        Status::Todo,
        Status::InProgress,
        Status::Done,
        Status::Skipped,
    ];

    pub fn next(self) -> Status {
        let i = Self::ALL.iter().position(|&s| s == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Todo => "todo",
            Status::InProgress => "in-progress",
            Status::Done => "done",
            Status::Skipped => "skipped",
        }
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Status {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|st| st.as_str() == s)
            .ok_or_else(|| {
                anyhow::anyhow!("invalid status {s:?} (todo, in-progress, done, skipped)")
            })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Choice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternative: Option<String>,
    #[serde(default)]
    pub status: Status,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default)]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    #[serde(default)]
    pub choices: BTreeMap<String, Choice>,
    #[serde(skip)]
    path: PathBuf,
}

/// Exodus working directory for a project root.
pub fn dir(root: &Path) -> PathBuf {
    root.join(".exodus")
}

impl State {
    /// Load the state for `root`, or an empty one.
    pub fn load(root: &Path) -> Result<State> {
        let path = dir(root).join("state.yaml");
        let mut st = match fs::read_to_string(&path) {
            Ok(s) => {
                serde_yaml::from_str(&s).with_context(|| format!("reading {}", path.display()))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State {
                version: 1,
                choices: BTreeMap::new(),
                path: PathBuf::new(),
            },
            Err(e) => return Err(e.into()),
        };
        st.path = path;
        Ok(st)
    }

    pub fn save(&self) -> Result<()> {
        if let Some(d) = self.path.parent() {
            fs::create_dir_all(d)?;
        }
        fs::write(&self.path, serde_yaml::to_string(self)?)?;
        Ok(())
    }

    pub fn get(&self, vendor: &str) -> Choice {
        self.choices.get(vendor).cloned().unwrap_or_default()
    }

    fn upsert(&mut self, vendor: &str) -> &mut Choice {
        let c = self.choices.entry(vendor.to_string()).or_default();
        c.updated_at = Some(Utc::now().with_nanosecond(0).unwrap_or_else(Utc::now));
        c
    }

    pub fn set_alternative(&mut self, vendor: &str, alt: &str) {
        self.upsert(vendor).alternative = Some(alt.to_string());
    }

    pub fn set_status(&mut self, vendor: &str, st: Status) {
        self.upsert(vendor).status = st;
    }
}

use chrono::Timelike as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let mut st = State::load(tmp.path()).unwrap();
        st.set_alternative("aws", "hetzner");
        st.set_status("aws", Status::InProgress);
        st.save().unwrap();
        let st = State::load(tmp.path()).unwrap();
        assert_eq!(st.get("aws").alternative.as_deref(), Some("hetzner"));
        assert_eq!(st.get("aws").status, Status::InProgress);
        assert_eq!(Status::Skipped.next(), Status::Todo);
    }
}
