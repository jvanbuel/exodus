//! Turns a scan report into a phased migration plan.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::catalog::{Alternative, Catalog, Difficulty, Vendor};
use crate::scan::{Evidence, Report};
use crate::state::{State, Status};

pub fn phase_title(n: u8) -> &'static str {
    match n {
        1 => "Quick wins — web assets, analytics & desktop apps",
        2 => "SaaS, collaboration & developer services",
        _ => "Infrastructure, data & hosting",
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    #[serde(skip)]
    pub vendor: &'static Vendor,
    #[serde(rename = "vendor")]
    pub vendor_id: String,
    pub vendor_name: String,
    pub category: String,
    pub difficulty: Difficulty,
    #[serde(skip)]
    pub alternative: Option<&'static Alternative>,
    #[serde(rename = "alternative", skip_serializing_if = "Option::is_none")]
    pub alt_id: Option<String>,
    #[serde(skip)]
    pub options: Vec<&'static Alternative>,
    pub status: Status,
    pub evidence: Vec<Evidence>,
    pub evidence_count: usize,
    pub steps: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub automations: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
    pub phase: u8,
    /// A vendor recorded in the state that is no longer detected.
    #[serde(
        rename = "no_longer_detected",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub gone: bool,
}

impl Item {
    pub fn new(cat: &'static Catalog, v: &'static Vendor, st: Option<&State>) -> Item {
        let ch = st.map(|s| s.get(&v.id)).unwrap_or_default();
        let options = cat.alternatives_for(v);
        let alternative = ch
            .alternative
            .as_deref()
            .and_then(|a| cat.alternative(a))
            .or_else(|| options.first().copied());
        Item {
            vendor: v,
            vendor_id: v.id.clone(),
            vendor_name: v.name.clone(),
            category: v.category.clone(),
            difficulty: v.difficulty,
            alt_id: alternative.map(|a| a.id.clone()),
            alternative,
            options,
            status: ch.status,
            evidence: vec![],
            evidence_count: 0,
            steps: v.steps.clone(),
            automations: v.automations.clone(),
            notes: v.notes.clone(),
            phase: cat.phase(v),
            gone: false,
        }
    }

    /// Counts as migrated.
    pub fn done(&self) -> bool {
        matches!(self.status, Status::Done | Status::Skipped) || self.gone
    }

    fn checkbox(&self) -> &'static str {
        match self.status {
            Status::Done => "[x]",
            Status::InProgress if !self.gone => "[~]",
            Status::Skipped => "[-]",
            _ if self.gone => "[x]",
            _ => "[ ]",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Phase {
    pub number: u8,
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub root: String,
    pub generated_at: DateTime<Utc>,
    pub phases: Vec<Phase>,
}

impl Plan {
    pub fn build(cat: &'static Catalog, rep: &Report, st: &State) -> Plan {
        let mut by_phase: BTreeMap<u8, Vec<Item>> = BTreeMap::new();
        for h in &rep.hits {
            let Some(v) = cat.vendor(&h.vendor) else {
                continue;
            };
            let mut it = Item::new(cat, v, Some(st));
            it.evidence = h.evidence.clone();
            it.evidence_count = h.count;
            by_phase.entry(it.phase).or_default().push(it);
        }
        // Vendors you worked on that are no longer detected: migrated.
        for (id, ch) in &st.choices {
            if rep.hit(id).is_some() || ch.status == Status::Todo {
                continue;
            }
            if let Some(v) = cat.vendor(id) {
                let mut it = Item::new(cat, v, Some(st));
                it.gone = true;
                by_phase.entry(it.phase).or_default().push(it);
            }
        }
        let phases = by_phase
            .into_iter()
            .map(|(number, mut items)| {
                items.sort_by(|a, b| {
                    (a.difficulty.rank(), &a.vendor_name)
                        .cmp(&(b.difficulty.rank(), &b.vendor_name))
                });
                Phase {
                    number,
                    title: phase_title(number).into(),
                    items,
                }
            })
            .collect();
        Plan {
            root: rep.root.clone(),
            generated_at: Utc::now(),
            phases,
        }
    }

    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.phases.iter().flat_map(|p| p.items.iter())
    }

    /// (migrated, total)
    pub fn progress(&self) -> (usize, usize) {
        self.items()
            .fold((0, 0), |(d, t), it| (d + it.done() as usize, t + 1))
    }

    pub fn markdown(&self, cat: &Catalog) -> String {
        let mut b = String::new();
        let (done, total) = self.progress();
        let _ = writeln!(b, "# Exodus migration plan\n");
        let _ = writeln!(
            b,
            "_Generated {} for `{}` — {done}/{total} vendors migrated._\n",
            self.generated_at.format("%Y-%m-%d"),
            self.root
        );
        if total == 0 {
            b.push_str("No US vendors detected. 🎉\n");
            return b;
        }
        b.push_str("## Overview\n\n| | Vendor | Category | Difficulty | Proposed alternative | Automation |\n|---|---|---|---|---|---|\n");
        for it in self.items() {
            let alt = it
                .alternative
                .map(|a| format!("{} ({})", a.name, a.country))
                .unwrap_or_else(|| "—".into());
            let auto = if it.automations.is_empty() {
                "—".into()
            } else {
                format!("`{}`", it.automations.join("`, `"))
            };
            let _ = writeln!(
                b,
                "| {} | {} | {} | {} | {alt} | {auto} |",
                it.checkbox(),
                it.vendor_name,
                cat.category(&it.category).name,
                it.difficulty
            );
        }
        b.push('\n');
        for ph in &self.phases {
            let _ = writeln!(b, "## Phase {} — {}\n", ph.number, ph.title);
            for it in &ph.items {
                let alt_name = it.alternative.map(|a| a.name.as_str()).unwrap_or("—");
                let _ = writeln!(b, "### {} {} → {alt_name}\n", it.checkbox(), it.vendor_name);
                if it.gone {
                    let _ = writeln!(
                        b,
                        "**Difficulty:** {} · ✅ no longer detected\n",
                        it.difficulty
                    );
                } else {
                    let _ = writeln!(
                        b,
                        "**Difficulty:** {} · **Detected via:** {} signal(s)\n",
                        it.difficulty, it.evidence_count
                    );
                }
                for (i, e) in it.evidence.iter().enumerate() {
                    if i == 5 {
                        let _ = writeln!(b, "- … and {} more", it.evidence_count - 5);
                        break;
                    }
                    let loc = e.location();
                    let loc = if loc.is_empty() {
                        String::new()
                    } else {
                        format!(" — `{loc}`")
                    };
                    let _ = writeln!(b, "- {}{loc}", e.detail);
                }
                if !it.evidence.is_empty() {
                    b.push('\n');
                }
                if !it.notes.is_empty() {
                    let _ = writeln!(b, "> {}\n", it.notes);
                }
                if let Some(a) = it.alternative {
                    let _ = writeln!(
                        b,
                        "**{}** ({}, {}) — {} {}\n",
                        a.name,
                        a.country,
                        a.region(),
                        a.description,
                        a.url
                    );
                }
                let others: Vec<String> = it
                    .options
                    .iter()
                    .filter(|o| it.alternative.is_none_or(|a| a.id != o.id))
                    .map(|o| format!("{} ({})", o.name, o.country))
                    .collect();
                if !others.is_empty() {
                    let _ = writeln!(b, "Other options: {}\n", others.join(", "));
                }
                if !it.steps.is_empty() {
                    b.push_str("Steps:\n\n");
                    for (i, s) in it.steps.iter().enumerate() {
                        let _ = writeln!(b, "{}. {s}", i + 1);
                    }
                    b.push('\n');
                }
                for a in &it.automations {
                    let to = it
                        .alt_id
                        .as_ref()
                        .map(|a| format!(" --to {a}"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        b,
                        "```sh\nexodus migrate {a} --vendor {v}{to}          # dry run\nexodus migrate {a} --vendor {v}{to} --apply\n```\n",
                        v = it.vendor_id
                    );
                }
            }
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::catalog;
    use crate::scan::{sort_hits, Evidence, Hit, Kind};

    #[test]
    fn build_phases_choices_and_progress() {
        let cat = catalog();
        let mut rep = Report {
            root: "/x".into(),
            scanned_at: Utc::now(),
            files_scanned: 0,
            system: false,
            domains: vec![],
            hits: vec![
                Hit {
                    vendor: "aws".into(),
                    count: 1,
                    evidence: vec![
                        Evidence::new(Kind::Terraform, "terraform provider aws").at("main.tf", 3)
                    ],
                },
                Hit {
                    vendor: "google-fonts".into(),
                    count: 1,
                    evidence: vec![],
                },
            ],
            warnings: vec![],
        };
        sort_hits(cat, &mut rep.hits);
        let tmp = tempfile::tempdir().unwrap();
        let mut st = State::load(tmp.path()).unwrap();
        st.set_alternative("aws", "hetzner");
        st.set_status("slack", Status::InProgress);

        let p = Plan::build(cat, &rep, &st);
        assert_eq!(
            p.phases.iter().map(|p| p.number).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let aws = p.items().find(|i| i.vendor_id == "aws").unwrap();
        assert_eq!(aws.alt_id.as_deref(), Some("hetzner"));
        let slack = p.items().find(|i| i.vendor_id == "slack").unwrap();
        assert!(slack.gone && slack.done());
        assert_eq!(p.progress(), (1, 3));
        let md = p.markdown(cat);
        for want in [
            "Phase 1",
            "Hetzner",
            "exodus migrate terraform-scaffold --vendor aws --to hetzner",
            "`main.tf:3`",
        ] {
            assert!(md.contains(want), "markdown missing {want:?}");
        }
    }
}
