//! Knowledge base of US vendors, how to detect them, and their European alternatives.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};

const RAW: &str = include_str!("catalog.yaml");

/// How hard it is to migrate away from a vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Difficulty {
    Low,
    #[default]
    Medium,
    High,
}

impl Difficulty {
    pub fn rank(self) -> u8 {
        self as u8
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Difficulty::Low => "low",
            Difficulty::Medium => "medium",
            Difficulty::High => "high",
        }
    }
}

impl std::fmt::Display for Difficulty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Detection signals. Package names ending in `*` are prefix matches.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Signals {
    pub npm: Vec<String>,
    pub pypi: Vec<String>,
    pub go: Vec<String>,
    pub cargo: Vec<String>,
    pub gem: Vec<String>,
    /// Terraform provider names, e.g. `aws`.
    pub terraform: Vec<String>,
    /// Substrings of container image references (`@dockerhub` = implicit Docker Hub).
    pub images: Vec<String>,
    /// Literal substrings searched for in source and config files.
    pub content: Vec<String>,
    /// Paths relative to a project root whose existence indicates usage.
    pub project_paths: Vec<String>,
    /// Paths relative to the home directory.
    pub home_paths: Vec<String>,
    /// Installed desktop application names (case-insensitive).
    pub apps: Vec<String>,
    /// Hostnames in git remotes.
    pub git_hosts: Vec<String>,
    /// MX / NS record suffixes for domain scans.
    pub mx: Vec<String>,
    pub ns: Vec<String>,
}

/// A (typically US-headquartered) service or product.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vendor {
    pub id: String,
    pub name: String,
    pub country: String,
    pub category: String,
    #[serde(default)]
    pub difficulty: Difficulty,
    #[serde(default)]
    pub detect: Signals,
    pub alternatives: Vec<String>,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub automations: Vec<String>,
    #[serde(default)]
    pub notes: String,
    /// Per alternative id: environment variables that repoint an app to it.
    #[serde(default)]
    pub env: BTreeMap<String, BTreeMap<String, String>>,
}

/// A European (or community open-source) product or service.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alternative {
    pub id: String,
    pub name: String,
    pub country: String,
    pub url: String,
    pub description: String,
    #[serde(default)]
    pub open_source: bool,
    #[serde(default)]
    pub self_hostable: bool,
    /// Install identifiers per package manager (brew, flatpak, winget).
    #[serde(default)]
    pub install: BTreeMap<String, String>,
    #[serde(default)]
    pub s3_endpoint: String,
    #[serde(default)]
    pub s3_region: String,
    #[serde(default)]
    pub rclone_provider: String,
    #[serde(default)]
    pub imap_host: String,
    #[serde(default)]
    pub terraform_provider: String,
    #[serde(default)]
    pub terraform_source: String,
    #[serde(default)]
    pub analytics_snippet: String,
    #[serde(default)]
    pub git_host: String,
}

impl Alternative {
    pub fn region(&self) -> &'static str {
        region(&self.country)
    }

    /// Short label such as `FR/EU` or `community`.
    pub fn tag(&self) -> String {
        if self.country == "OSS" {
            "community".into()
        } else {
            format!("{}/{}", self.country, self.region())
        }
    }
}

const EU: &[&str] = &[
    "AT", "BE", "BG", "HR", "CY", "CZ", "DK", "EE", "FI", "FR", "DE", "GR", "HU", "IE", "IT", "LV",
    "LT", "LU", "MT", "NL", "PL", "PT", "RO", "SK", "SI", "ES", "SE",
];

/// Classify a country code: `EU`, `EEA`, `Europe` (non-EU European), `OSS` or `Other`.
pub fn region(country: &str) -> &'static str {
    let c = country.to_ascii_uppercase();
    match c.as_str() {
        _ if EU.contains(&c.as_str()) => "EU",
        "NO" | "IS" | "LI" => "EEA",
        "CH" | "UK" | "GB" => "Europe",
        "OSS" => "OSS",
        _ => "Other",
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Category {
    pub id: String,
    pub name: String,
    pub phase: u8,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub categories: Vec<Category>,
    pub vendors: Vec<Vendor>,
    pub alternatives: Vec<Alternative>,
    #[serde(skip)]
    vendor_idx: HashMap<String, usize>,
    #[serde(skip)]
    alt_idx: HashMap<String, usize>,
    #[serde(skip)]
    cat_idx: HashMap<String, usize>,
}

impl Catalog {
    /// Parse and validate a catalogue.
    pub fn parse(src: &str) -> Result<Catalog> {
        let mut c: Catalog = serde_yaml::from_str(src).context("parsing catalogue")?;
        for (i, cat) in c.categories.iter().enumerate() {
            c.cat_idx.insert(cat.id.clone(), i);
        }
        for (i, a) in c.alternatives.iter().enumerate() {
            if c.alt_idx.insert(a.id.clone(), i).is_some() {
                bail!("duplicate alternative {:?}", a.id);
            }
        }
        for (i, v) in c.vendors.iter().enumerate() {
            if c.vendor_idx.insert(v.id.clone(), i).is_some() {
                bail!("duplicate vendor {:?}", v.id);
            }
            if !c.cat_idx.contains_key(&v.category) {
                bail!("vendor {:?}: unknown category {:?}", v.id, v.category);
            }
            for a in v.alternatives.iter().chain(v.env.keys()) {
                if !c.alt_idx.contains_key(a) {
                    bail!("vendor {:?}: unknown alternative {:?}", v.id, a);
                }
            }
        }
        Ok(c)
    }

    pub fn vendor(&self, id: &str) -> Option<&Vendor> {
        self.vendor_idx.get(id).map(|&i| &self.vendors[i])
    }

    pub fn alternative(&self, id: &str) -> Option<&Alternative> {
        self.alt_idx.get(id).map(|&i| &self.alternatives[i])
    }

    pub fn category(&self, id: &str) -> &Category {
        static FALLBACK: OnceLock<Category> = OnceLock::new();
        match self.cat_idx.get(id) {
            Some(&i) => &self.categories[i],
            None => FALLBACK.get_or_init(|| Category {
                id: "other".into(),
                name: "Other".into(),
                phase: 3,
            }),
        }
    }

    pub fn phase(&self, v: &Vendor) -> u8 {
        self.category(&v.category).phase
    }

    pub fn alternatives_for(&self, v: &Vendor) -> Vec<&Alternative> {
        v.alternatives
            .iter()
            .filter_map(|id| self.alternative(id))
            .collect()
    }

    /// Vendors whose id, name or category matches `q` (case-insensitive), in plan order.
    pub fn search(&self, q: &str) -> Vec<&Vendor> {
        let q = q.trim().to_lowercase();
        let mut out: Vec<&Vendor> = self
            .vendors
            .iter()
            .filter(|v| {
                q.is_empty()
                    || v.id.to_lowercase().contains(&q)
                    || v.name.to_lowercase().contains(&q)
                    || v.category.contains(&q)
                    || self.category(&v.category).name.to_lowercase().contains(&q)
            })
            .collect();
        out.sort_by(|a, b| {
            (self.phase(a), &a.category, &a.name).cmp(&(self.phase(b), &b.category, &b.name))
        });
        out
    }
}

/// The embedded catalogue.
pub fn catalog() -> &'static Catalog {
    static CAT: OnceLock<Catalog> = OnceLock::new();
    CAT.get_or_init(|| Catalog::parse(RAW).expect("embedded catalogue is invalid"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_catalog_is_valid() {
        let c = Catalog::parse(RAW).unwrap();
        assert!(c.vendors.len() >= 50 && c.alternatives.len() >= 50);
        for a in &c.alternatives {
            assert!(
                !a.name.is_empty() && !a.url.is_empty() && !a.description.is_empty(),
                "{}",
                a.id
            );
            assert_ne!(
                a.region(),
                "Other",
                "alternative {} is not European ({})",
                a.id,
                a.country
            );
        }
        for v in &c.vendors {
            assert!(
                !v.alternatives.is_empty(),
                "vendor {} has no alternatives",
                v.id
            );
        }
    }

    #[test]
    fn rejects_unknown_fields() {
        let bad = "categories: []\nvendors: []\nalternatives:\n  - {id: x, name: A (b, c), country: FR, url: u, description: d}\n";
        assert!(Catalog::parse(bad).is_err());
    }

    #[test]
    fn regions() {
        for (c, r) in [
            ("FR", "EU"),
            ("NO", "EEA"),
            ("CH", "Europe"),
            ("US", "Other"),
            ("OSS", "OSS"),
        ] {
            assert_eq!(region(c), r);
        }
    }
}
