//! Detects usage of catalogued vendors in a local software stack.

mod dns;
mod project;
mod system;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::catalog::{catalog, Catalog};

pub use dns::{lookup, RecordType};
pub use project::{is_text_file, walk, Entry, SKIP_DIRS};
pub use system::installed_apps;

/// Kind of evidence, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dns,
    App,
    Home,
    Git,
    Terraform,
    Package,
    Image,
    Path,
    Content,
}

/// A single observation that a vendor is in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Evidence {
    pub kind: Kind,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
}

impl Evidence {
    pub fn new(kind: Kind, detail: impl Into<String>) -> Self {
        Evidence {
            kind,
            detail: detail.into(),
            file: None,
            line: None,
        }
    }
    pub fn at(mut self, file: impl Into<String>, line: usize) -> Self {
        self.file = Some(file.into());
        self.line = (line > 0).then_some(line);
        self
    }
    pub fn in_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }
    /// `file:line`, `file` or empty.
    pub fn location(&self) -> String {
        match (&self.file, self.line) {
            (Some(f), Some(l)) => format!("{f}:{l}"),
            (Some(f), None) => f.clone(),
            _ => String::new(),
        }
    }
}

/// All evidence found for one vendor.
#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub vendor: String,
    pub evidence: Vec<Evidence>,
    /// Total evidence count (`evidence` may be truncated).
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub root: String,
    pub scanned_at: DateTime<Utc>,
    pub files_scanned: usize,
    pub system: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<String>,
    pub hits: Vec<Hit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Report {
    pub fn hit(&self, vendor: &str) -> Option<&Hit> {
        self.hits.iter().find(|h| h.vendor == vendor)
    }
}

pub type Resolver = dyn Fn(&str, RecordType) -> Result<Vec<String>> + Send + Sync;

/// Scan options.
#[derive(Default)]
pub struct Options {
    pub root: Option<PathBuf>,
    /// Scan installed apps and home-directory configs.
    pub system: bool,
    /// Domains whose MX/NS records are checked.
    pub domains: Vec<String>,
    pub max_file_size: u64,
    /// DNS resolver override (tests).
    pub resolver: Option<Box<Resolver>>,
}

impl Options {
    pub fn project(root: impl Into<PathBuf>) -> Self {
        Options {
            root: Some(root.into()),
            ..Default::default()
        }
    }
}

const MAX_EVIDENCE: usize = 200;

#[derive(Default)]
pub(crate) struct Collector {
    hits: HashMap<String, Hit>,
    seen: HashSet<(String, Kind, String, Option<String>)>,
}

impl Collector {
    pub(crate) fn add(&mut self, vendor: &str, e: Evidence) {
        let key = (vendor.to_string(), e.kind, e.detail.clone(), e.file.clone());
        if !self.seen.insert(key) {
            return;
        }
        let h = self.hits.entry(vendor.to_string()).or_insert_with(|| Hit {
            vendor: vendor.to_string(),
            evidence: vec![],
            count: 0,
        });
        h.count += 1;
        if h.evidence.len() < MAX_EVIDENCE {
            h.evidence.push(e);
        }
    }

    #[cfg(test)]
    pub(crate) fn has(&self, vendor: &str) -> bool {
        self.hits.contains_key(vendor)
    }
}

/// Order hits by migration phase, then difficulty, then name.
pub fn sort_hits(cat: &Catalog, hits: &mut [Hit]) {
    hits.sort_by_cached_key(|h| match cat.vendor(&h.vendor) {
        Some(v) => (cat.phase(v), v.difficulty.rank(), v.name.clone()),
        None => (9, 9, h.vendor.clone()),
    });
}

/// Run a scan.
pub fn run(opts: &Options) -> Result<Report> {
    let cat = catalog();
    let m = Matcher::new(cat);
    let mut col = Collector::default();
    let mut rep = Report {
        root: opts
            .root
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        scanned_at: Utc::now(),
        files_scanned: 0,
        system: opts.system,
        domains: opts.domains.clone(),
        hits: vec![],
        warnings: vec![],
    };
    let max = if opts.max_file_size == 0 {
        1 << 20
    } else {
        opts.max_file_size
    };
    if let Some(root) = &opts.root {
        let (n, warns) = project::scan_project(root, max, &m, &mut col)?;
        rep.files_scanned = n;
        rep.warnings.extend(warns);
    }
    if opts.system {
        rep.warnings.extend(system::scan_system(&m, &mut col));
    }
    for d in &opts.domains {
        let res: &Resolver = match &opts.resolver {
            Some(r) => r.as_ref(),
            None => &|name: &str, t: RecordType| lookup(name, t),
        };
        rep.warnings.extend(dns::scan_domain(d, res, &m, &mut col));
    }
    let mut hits: Vec<Hit> = col.hits.into_values().collect();
    for h in &mut hits {
        h.evidence.sort_by_key(|e| (e.kind, e.location()));
    }
    sort_hits(cat, &mut hits);
    rep.hits = hits;
    Ok(rep)
}

/// Lookup tables derived from the catalogue.
pub(crate) struct Matcher {
    pkg_exact: HashMap<&'static str, HashMap<String, Vec<String>>>,
    pkg_prefix: HashMap<&'static str, Vec<(String, String)>>,
    pub(crate) tf: HashMap<String, Vec<String>>,
    pub(crate) images: Vec<(String, String)>,
    pub(crate) content: Vec<(String, String)>,
    pub(crate) paths: Vec<(String, String)>,
    pub(crate) home: Vec<(String, String)>,
    pub(crate) apps: HashMap<String, Vec<String>>,
    pub(crate) git: Vec<(String, String)>,
    pub(crate) mx: Vec<(String, String)>,
    pub(crate) ns: Vec<(String, String)>,
}

pub(crate) fn norm_pkg(eco: &str, name: &str) -> String {
    let n = name.trim();
    match eco {
        "pypi" => n.to_lowercase().replace(['_', '.'], "-"),
        "go" => n.to_string(),
        _ => n.to_lowercase(),
    }
}

impl Matcher {
    pub(crate) fn new(cat: &Catalog) -> Self {
        let mut m = Matcher {
            pkg_exact: HashMap::new(),
            pkg_prefix: HashMap::new(),
            tf: HashMap::new(),
            images: vec![],
            content: vec![],
            paths: vec![],
            home: vec![],
            apps: HashMap::new(),
            git: vec![],
            mx: vec![],
            ns: vec![],
        };
        for v in &cat.vendors {
            let d = &v.detect;
            for (eco, names) in [
                ("npm", &d.npm),
                ("pypi", &d.pypi),
                ("go", &d.go),
                ("cargo", &d.cargo),
                ("gem", &d.gem),
            ] {
                for n in names {
                    if let Some(p) = n.strip_suffix('*') {
                        m.pkg_prefix
                            .entry(eco)
                            .or_default()
                            .push((norm_pkg(eco, p), v.id.clone()));
                    } else {
                        m.pkg_exact
                            .entry(eco)
                            .or_default()
                            .entry(norm_pkg(eco, n))
                            .or_default()
                            .push(v.id.clone());
                    }
                }
            }
            for t in &d.terraform {
                m.tf.entry(t.clone()).or_default().push(v.id.clone());
            }
            let pairs = |xs: &[String], lower: bool| -> Vec<(String, String)> {
                xs.iter()
                    .map(|s| {
                        (
                            if lower { s.to_lowercase() } else { s.clone() },
                            v.id.clone(),
                        )
                    })
                    .collect()
            };
            m.images.extend(pairs(&d.images, false));
            m.content.extend(pairs(&d.content, false));
            m.paths.extend(pairs(&d.project_paths, false));
            m.home.extend(pairs(&d.home_paths, false));
            m.git.extend(pairs(&d.git_hosts, true));
            m.mx.extend(pairs(&d.mx, true));
            m.ns.extend(pairs(&d.ns, true));
            for a in &d.apps {
                m.apps
                    .entry(a.to_lowercase())
                    .or_default()
                    .push(v.id.clone());
            }
        }
        m
    }

    pub(crate) fn package_vendors(&self, eco: &str, name: &str) -> Vec<String> {
        let n = norm_pkg(eco, name);
        let mut out: Vec<String> = self
            .pkg_exact
            .get(eco)
            .and_then(|m| m.get(&n))
            .cloned()
            .unwrap_or_default();
        if let Some(rules) = self.pkg_prefix.get(eco) {
            out.extend(
                rules
                    .iter()
                    .filter(|(p, _)| n.starts_with(p.as_str()))
                    .map(|(_, v)| v.clone()),
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    pub(crate) fn sample() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/sample-stack")
    }

    #[test]
    fn scans_sample_stack() {
        let rep = run(&Options::project(sample())).unwrap();
        for id in [
            "google-fonts",
            "google-analytics",
            "aws",
            "openai",
            "anthropic",
            "sentry",
            "stripe",
            "firebase",
            "algolia",
            "vercel",
            "sendgrid",
            "datadog",
            "slack",
            "github",
            "docker-hub",
            "mongodb-atlas",
            "route53",
        ] {
            assert!(rep.hit(id).is_some(), "expected {id} to be detected");
        }
        assert!(rep.hit("gcp").is_none(), "fonts.googleapis.com is not GCP");
        let hub = rep.hit("docker-hub").unwrap();
        assert!(
            hub.evidence
                .iter()
                .all(|e| !e.detail.starts_with("image base ")),
            "build stage alias reported as image"
        );
    }

    #[test]
    fn domain_scan() {
        let opts = Options {
            domains: vec!["example.com".into()],
            resolver: Some(Box::new(|_: &str, t: RecordType| {
                Ok(match t {
                    RecordType::Mx => vec!["aspmx.l.google.com.".into()],
                    RecordType::Ns => vec!["ns-1.awsdns-01.org.".into()],
                })
            })),
            ..Default::default()
        };
        let rep = run(&opts).unwrap();
        assert!(rep.hit("google-workspace").is_some());
        assert!(rep.hit("route53").is_some());
    }
}
