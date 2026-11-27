//! Move DNS zones from Cloudflare / Route 53 / Google Cloud DNS to deSEC, bunny.net or Hetzner.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::LazyLock;

use anyhow::{bail, Context as _, Result};
use regex::Regex;
use serde_json::{json, Value};

use super::zone::{fqdn, parse_zone, quote_txt, unquote_txt, write_zone, Record};
use super::{out_dir, walk_text, Automation, Change, Context, Outcome, ParamSpec};

pub static DNS: Automation = Automation {
    id: "dns-zone",
    title: "Move DNS zones to an EU provider",
    description: "Builds a clean zone file from your Terraform or an exported zone, and generates export, import (deSEC, bunny.net, Hetzner) and verification scripts.",
    params: &[
        ParamSpec { name: "domain", description: "zone(s) to migrate, comma-separated (default: zones found in Terraform)", default: "" },
        ParamSpec { name: "zone-file", description: "BIND zone file exported from the current provider (instead of Terraform)", default: "" },
    ],
    needs_vendor: true,
    plan: plan_dns,
};

/// Supported targets: (alternative id, nameservers, token env var).
const TARGETS: &[(&str, &[&str], &str)] = &[
    ("desec", &["ns1.desec.io", "ns2.desec.org"], "DESEC_TOKEN"),
    (
        "bunny",
        &["kiki.bunny.net", "coco.bunny.net"],
        "BUNNY_API_KEY",
    ),
    (
        "hetzner",
        &[
            "hydrogen.ns.hetzner.com",
            "oxygen.ns.hetzner.com",
            "helium.ns.hetzner.de",
        ],
        "HCLOUD_TOKEN",
    ),
];

// ── Terraform extraction ─────────────────────────────────────────────────

/// Prefix marking an unquoted (computed) list item.
const COMPUTED: char = '\0';

#[derive(Debug, Clone)]
enum TfValue {
    Str(String),
    List(Vec<String>),
    Raw(String),
}

#[derive(Debug)]
struct TfBlock {
    kind: String,
    name: String,
    file: String,
    line: usize,
    attrs: BTreeMap<String, TfValue>,
    /// Names of nested blocks (e.g. `alias`).
    nested: BTreeSet<String>,
}

impl TfBlock {
    fn str(&self, k: &str) -> Option<&str> {
        match self.attrs.get(k)? {
            TfValue::Str(s) | TfValue::Raw(s) => Some(s),
            TfValue::List(_) => None,
        }
    }
    fn list(&self, k: &str) -> Vec<String> {
        match self.attrs.get(k) {
            Some(TfValue::List(l)) => l.clone(),
            Some(TfValue::Str(s)) => vec![s.clone()],
            _ => vec![],
        }
    }
}

/// Parse a HCL string literal starting at `s[0] == '"'`; returns (value, bytes consumed).
fn hcl_string(s: &str) -> Option<(String, usize)> {
    let mut out = String::new();
    let mut esc = false;
    for (i, c) in s.char_indices().skip(1) {
        if esc {
            out.push(match c {
                'n' => '\n',
                't' => '\t',
                c => c,
            });
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            return Some((out, i + 1));
        } else {
            out.push(c);
        }
    }
    None
}

fn hcl_value(v: &str) -> TfValue {
    let v = v.trim();
    if v.starts_with('"') {
        if let Some((s, n)) = hcl_string(v) {
            if v[n..].trim().is_empty() {
                return TfValue::Str(s);
            }
        }
    }
    if let Some(inner) = v
        .strip_prefix('[')
        .and_then(|x| x.trim_end().strip_suffix(']'))
    {
        let mut items = vec![];
        let mut rest = inner.trim_start();
        while !rest.is_empty() {
            if rest.starts_with('"') {
                let Some((s, n)) = hcl_string(rest) else {
                    break;
                };
                items.push(s);
                rest = &rest[n..];
            } else {
                let end = rest.find(',').unwrap_or(rest.len());
                items.push(format!("{COMPUTED}{}", rest[..end].trim()));
                rest = &rest[end..];
            }
            rest = rest.trim_start().trim_start_matches(',').trim_start();
        }
        return TfValue::List(items);
    }
    TfValue::Raw(v.to_string())
}

/// Count `{` minus `}` outside string literals.
fn brace_delta(line: &str) -> i32 {
    let (mut d, mut in_q, mut esc) = (0, false, false);
    for c in line.chars() {
        match c {
            _ if esc => esc = false,
            '\\' if in_q => esc = true,
            '"' => in_q = !in_q,
            '{' if !in_q => d += 1,
            '}' if !in_q => d -= 1,
            '#' if !in_q => break,
            _ => {}
        }
    }
    d
}

fn tf_blocks(root: &std::path::Path) -> Vec<TfBlock> {
    static START: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^\s*resource\s+"([a-z0-9_]+)"\s+"([A-Za-z0-9_-]+)"\s*\{\s*$"#).unwrap()
    });
    static ATTR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$").unwrap());
    static NESTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*\{").unwrap());
    let mut out = vec![];
    walk_text(root, Some(&["tf"]), &mut |rel, data| {
        let lines: Vec<&str> = data.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let Some(c) = START.captures(lines[i]) else {
                i += 1;
                continue;
            };
            let mut b = TfBlock {
                kind: c[1].into(),
                name: c[2].into(),
                file: rel.into(),
                line: i + 1,
                attrs: BTreeMap::new(),
                nested: BTreeSet::new(),
            };
            let mut depth = 1;
            i += 1;
            while i < lines.len() && depth > 0 {
                let line = lines[i];
                if depth == 1 {
                    if let Some(a) = ATTR.captures(line) {
                        let mut value = a[2].to_string();
                        // multi-line list
                        if value.trim_start().starts_with('[') && !value.contains(']') {
                            while i + 1 < lines.len() {
                                i += 1;
                                value.push(' ');
                                value.push_str(lines[i].trim());
                                if lines[i].contains(']') {
                                    break;
                                }
                            }
                        }
                        b.attrs.insert(a[1].to_string(), hcl_value(&value));
                    } else if let Some(n) = NESTED.captures(line) {
                        b.nested.insert(n[1].to_string());
                    }
                }
                depth += brace_delta(line);
                i += 1;
            }
            out.push(b);
        }
    });
    out
}

/// Interpolate `${type.name.attr}` references from other blocks.
fn resolve(s: &str, blocks: &[TfBlock]) -> String {
    static INTERP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$\{\s*([a-z0-9_]+)\.([A-Za-z0-9_-]+)\.([a-z_]+)\s*\}").unwrap()
    });
    INTERP
        .replace_all(s, |c: &regex::Captures| {
            blocks
                .iter()
                .find(|b| b.kind == c[1] && b.name == c[2])
                .and_then(|b| b.str(&c[3]))
                .map(String::from)
                .unwrap_or_else(|| c[0].to_string())
        })
        .into_owned()
}

/// Zone (domain) a record block belongs to, via a `type.name.*` reference.
fn zone_of<'a>(
    b: &TfBlock,
    attr: &str,
    zone_kind: &str,
    zones: &'a BTreeMap<(String, String), String>,
) -> Option<&'a String> {
    let raw = b.str(attr)?;
    let re = Regex::new(&format!(r"{zone_kind}\.([A-Za-z0-9_-]+)")).ok()?;
    let name = re.captures(raw)?.get(1)?.as_str().to_string();
    zones.get(&(zone_kind.to_string(), name))
}

fn absolute(v: &str) -> String {
    if v.ends_with('.') {
        v.to_lowercase()
    } else {
        format!("{}.", v.to_lowercase())
    }
}

/// Make API-style (absolute, unquoted) values zone-file safe.
fn api_rdata(rtype: &str, v: &str) -> String {
    let v = v.trim();
    match rtype {
        "TXT" | "SPF" => quote_txt(v),
        "CNAME" | "NS" | "PTR" | "DNAME" => absolute(v),
        "MX" => match v.split_once(char::is_whitespace) {
            Some((p, host)) => format!("{p} {}", absolute(host.trim())),
            None => absolute(v),
        },
        "SRV" => {
            let mut f: Vec<String> = v.split_whitespace().map(String::from).collect();
            if let Some(last) = f.last_mut() {
                *last = absolute(last);
            }
            f.join(" ")
        }
        _ => v.to_string(),
    }
}

/// Owner name: absolute if it already ends with the zone, else relative to it.
fn owner(name: &str, domain: &str) -> String {
    let n = name.trim().trim_end_matches('.').to_lowercase();
    if n.is_empty() || n == "@" || n == domain {
        fqdn(domain)
    } else if n.ends_with(&format!(".{domain}")) {
        fqdn(&n)
    } else {
        format!("{n}.{}", fqdn(domain))
    }
}

struct Extracted {
    zones: BTreeMap<String, Vec<Record>>,
    notes: Vec<String>,
}

fn from_terraform(vendor: &str, root: &std::path::Path) -> Extracted {
    let blocks = tf_blocks(root);
    let (zone_kind, zone_attrs, record_kinds): (&str, &[&str], &[&str]) = match vendor {
        "route53" => ("aws_route53_zone", &["name"], &["aws_route53_record"]),
        "cloudflare" => (
            "cloudflare_zone",
            &["zone", "name"],
            &["cloudflare_record", "cloudflare_dns_record"],
        ),
        _ => (
            "google_dns_managed_zone",
            &["dns_name"],
            &["google_dns_record_set"],
        ),
    };
    let mut zone_names = BTreeMap::new();
    let mut ex = Extracted {
        zones: BTreeMap::new(),
        notes: vec![],
    };
    for b in blocks.iter().filter(|b| b.kind == zone_kind) {
        if let Some(d) = zone_attrs.iter().find_map(|a| b.str(a)) {
            let d = resolve(d, &blocks).trim_end_matches('.').to_lowercase();
            zone_names.insert((b.kind.clone(), b.name.clone()), d.clone());
            ex.zones.entry(d).or_default();
        }
    }
    let only_zone = (zone_names.len() == 1)
        .then(|| zone_names.values().next().cloned())
        .flatten();
    for b in blocks
        .iter()
        .filter(|b| record_kinds.contains(&b.kind.as_str()))
    {
        let addr = format!("{}.{} ({}:{})", b.kind, b.name, b.file, b.line);
        let zone_attr = if vendor == "google-dns" {
            "managed_zone"
        } else {
            "zone_id"
        };
        let Some(domain) = zone_of(b, zone_attr, zone_kind, &zone_names)
            .cloned()
            .or(only_zone.clone())
        else {
            ex.notes.push(format!(
                "{addr}: cannot tell which zone it belongs to — skipped."
            ));
            continue;
        };
        if b.nested.contains("alias") {
            ex.notes.push(format!("{addr}: Route 53 ALIAS record — replace with A/AAAA records (or a CNAME off the apex) by hand."));
            continue;
        }
        let rtype = b.str("type").unwrap_or("").to_uppercase();
        let name = resolve(b.str("name").unwrap_or("@"), &blocks);
        let mut ttl: u32 = b.str("ttl").and_then(|t| t.parse().ok()).unwrap_or(300);
        if ttl <= 1 {
            ttl = 300; // Cloudflare "automatic"
        }
        let values: Vec<String> = match vendor {
            "route53" => b.list("records"),
            "google-dns" => b.list("rrdatas"),
            _ => {
                let v = ["content", "value"]
                    .iter()
                    .find_map(|k| match b.attrs.get(*k) {
                        Some(TfValue::Str(s)) => Some(s.clone()),
                        Some(TfValue::Raw(r)) => Some(format!("{COMPUTED}{r}")),
                        _ => None,
                    });
                match (v, b.str("priority")) {
                    (Some(v), Some(p)) if rtype == "MX" => vec![format!("{p} {v}")],
                    (Some(v), _) => vec![v],
                    (None, _) => vec![],
                }
            }
        };
        if b.str("proxied") == Some("true") {
            ex.notes.push(format!("{addr}: proxied through Cloudflare — the record will now expose your origin; put a CDN (e.g. bunny.net) in front if needed."));
        }
        let values: Vec<String> = values.iter().map(|v| resolve(v, &blocks)).collect();
        if rtype.is_empty()
            || values.is_empty()
            || values
                .iter()
                .any(|v| v.starts_with(COMPUTED) || v.contains("${"))
        {
            ex.notes.push(format!(
                "{addr}: computed or unsupported value — add it to the zone file by hand."
            ));
            continue;
        }
        let own = owner(&resolve(&name, &blocks), &domain);
        let text: String = values
            .iter()
            .map(|v| {
                let v = if vendor == "google-dns" {
                    v.clone()
                } else {
                    api_rdata(&rtype, v)
                };
                format!("{own} {ttl} IN {rtype} {v}\n")
            })
            .collect();
        match parse_zone(&text, &domain, ttl) {
            Ok(rs) => ex.zones.entry(domain).or_default().extend(rs),
            Err(e) => ex.notes.push(format!("{addr}: {e}")),
        }
    }
    ex
}

// ── target payloads ──────────────────────────────────────────────────────

/// Records the new provider manages itself.
fn managed(r: &Record, domain: &str) -> bool {
    r.rtype == "SOA" || (r.rtype == "NS" && r.name == fqdn(domain))
}

fn desec_rrsets(domain: &str, records: &[Record]) -> (Value, Vec<String>) {
    let mut groups: BTreeMap<(String, String), (u32, Vec<String>)> = BTreeMap::new();
    for r in records {
        let g = groups
            .entry((r.subname(domain), r.rtype.clone()))
            .or_insert((u32::MAX, vec![]));
        g.0 = g.0.min(r.ttl);
        g.1.push(r.rdata.clone());
    }
    let mut notes = vec![];
    let sets: Vec<Value> = groups
        .into_iter()
        .map(|((subname, rtype), (ttl, records))| {
            if ttl < 3600 {
                notes.push(format!(
                    "{} {rtype}: TTL {ttl} raised to deSEC's minimum of 3600.",
                    if subname.is_empty() { "@" } else { &subname }
                ));
            }
            json!({"subname": subname, "type": rtype, "ttl": ttl.max(3600), "records": records})
        })
        .collect();
    (Value::Array(sets), notes)
}

fn bunny_records(domain: &str, records: &[Record]) -> (Value, Vec<String>) {
    let mut notes = vec![];
    let mut out = vec![];
    for r in records {
        let sub = r.subname(domain);
        let f: Vec<&str> = r.rdata.split_whitespace().collect();
        let strip = |s: &str| s.trim_end_matches('.').to_string();
        // bunny.net record types: 0 A, 1 AAAA, 2 CNAME, 3 TXT, 4 MX, 6 Flatten, 8 SRV, 9 CAA, 10 PTR, 12 NS
        let rec = match r.rtype.as_str() {
            "A" => json!({"Type": 0, "Value": r.rdata}),
            "AAAA" => json!({"Type": 1, "Value": r.rdata}),
            "CNAME" if sub.is_empty() => json!({"Type": 6, "Value": strip(&r.rdata)}),
            "CNAME" => json!({"Type": 2, "Value": strip(&r.rdata)}),
            "TXT" | "SPF" => json!({"Type": 3, "Value": unquote_txt(&r.rdata)}),
            "MX" if f.len() == 2 => {
                json!({"Type": 4, "Priority": f[0].parse::<u32>().unwrap_or(10), "Value": strip(f[1])})
            }
            "SRV" if f.len() == 4 => json!({
                "Type": 8, "Priority": f[0].parse::<u32>().unwrap_or(0), "Weight": f[1].parse::<u32>().unwrap_or(0),
                "Port": f[2].parse::<u32>().unwrap_or(0), "Value": strip(f[3])
            }),
            "CAA" if f.len() >= 3 => {
                json!({"Type": 9, "Flags": f[0].parse::<u32>().unwrap_or(0), "Tag": f[1], "Value": unquote_txt(&f[2..].join(" "))})
            }
            "PTR" => json!({"Type": 10, "Value": strip(&r.rdata)}),
            "NS" => json!({"Type": 12, "Value": strip(&r.rdata)}),
            other => {
                notes.push(format!("{} {other}: not supported by the bunny.net importer — add it in the dashboard.", r.name));
                continue;
            }
        };
        let mut rec = rec;
        rec["Name"] = json!(sub);
        rec["Ttl"] = json!(r.ttl);
        out.push(rec);
    }
    if records
        .iter()
        .any(|r| r.rtype == "CNAME" && r.subname(domain).is_empty())
    {
        notes.push("The apex CNAME was converted to a bunny.net Flatten record.".into());
    }
    (Value::Array(out), notes)
}

// ── scripts ──────────────────────────────────────────────────────────────

const HEADER: &str = "#!/usr/bin/env bash\nset -euo pipefail\ncd \"$(dirname \"$0\")\"\n";

fn export_script(vendor: &str, domain: &str) -> String {
    let body = match vendor {
        "cloudflare" => {
            r#"command -v jq >/dev/null || { echo "jq is required"; exit 1; }
: "${CLOUDFLARE_API_TOKEN:?set CLOUDFLARE_API_TOKEN (Zone.DNS read)}"
API=https://api.cloudflare.com/client/v4
AUTH=(-H "Authorization: Bearer $CLOUDFLARE_API_TOKEN")
ZONE_ID=$(curl -fsS "${AUTH[@]}" "$API/zones?name=$DOMAIN" | jq -r '.result[0].id')
curl -fsS "${AUTH[@]}" "$API/zones/$ZONE_ID/dns_records/export" > "$DOMAIN.exported.zone"
"#
        }
        "route53" => {
            r#"command -v jq >/dev/null || { echo "jq is required"; exit 1; }
ZONE_ID=$(aws route53 list-hosted-zones-by-name --dns-name "$DOMAIN" --query 'HostedZones[0].Id' --output text)
aws route53 list-resource-record-sets --hosted-zone-id "$ZONE_ID" --output json | jq -r '
  .ResourceRecordSets[] |
  if .AliasTarget then "; ALIAS \(.Name) \(.Type) -> \(.AliasTarget.DNSName) (convert by hand)"
  else . as $r | .ResourceRecords[] | "\($r.Name) \($r.TTL) IN \($r.Type) \(.Value)" end' \
  | sed 's/\\052/*/g' > "$DOMAIN.exported.zone"
"#
        }
        _ => {
            r#"ZONE=$(gcloud dns managed-zones list --filter="dnsName=$DOMAIN." --format='value(name)' | head -1)
gcloud dns record-sets export "$DOMAIN.exported.zone" --zone="$ZONE" --zone-file-format
"#
        }
    };
    format!(
        "{HEADER}# Generated by exodus: export the live {domain} zone.\nDOMAIN={domain}\n{body}echo \"Exported to $PWD/$DOMAIN.exported.zone\"\necho \"Next: exodus migrate dns-zone --vendor {vendor} --set domain=$DOMAIN --set zone-file=$PWD/$DOMAIN.exported.zone\"\n"
    )
}

fn import_script(target: &str, domain: &str, env: &str) -> String {
    let body = match target {
        "desec" => {
            r#"API=https://desec.io/api/v1
AUTH=(-H "Authorization: Token $DESEC_TOKEN" -H "Content-Type: application/json")
# Create the domain (409/400 if it already exists is fine).
curl -sS "${AUTH[@]}" -X POST "$API/domains/" -d "{\"name\": \"$DOMAIN\"}" || true
echo
# Bulk-replace all record sets.
curl -fsS "${AUTH[@]}" -X PUT "$API/domains/$DOMAIN/rrsets/" --data @rrsets.json > /dev/null
echo "Imported $(jq length rrsets.json) record sets."
curl -fsS "${AUTH[@]}" "$API/domains/$DOMAIN/" | jq -r '"DS records for your registrar:", (.keys[]?.ds[]?)'
"#
        }
        "bunny" => {
            r#"API=https://api.bunny.net
AUTH=(-H "AccessKey: $BUNNY_API_KEY" -H "Content-Type: application/json")
ZONE_ID=$(curl -fsS "${AUTH[@]}" "$API/dnszone?search=$DOMAIN" | jq -r --arg d "$DOMAIN" '.Items[]? | select(.Domain==$d) | .Id' | head -1)
if [[ -z "$ZONE_ID" ]]; then
  ZONE_ID=$(curl -fsS "${AUTH[@]}" -X POST "$API/dnszone" -d "{\"Domain\": \"$DOMAIN\"}" | jq -r '.Id')
fi
echo "bunny.net zone id: $ZONE_ID"
jq -c '.[]' records.json | while read -r rec; do
  curl -fsS "${AUTH[@]}" -X PUT "$API/dnszone/$ZONE_ID/records" -d "$rec" > /dev/null && echo "  + $(jq -r '.Name' <<<"$rec") (type $(jq -r '.Type' <<<"$rec"))"
done
"#
        }
        _ => {
            r#"API=https://api.hetzner.cloud/v1
jq -n --arg name "$DOMAIN" --rawfile zf "$DOMAIN.zone" '{name: $name, mode: "primary", zonefile: $zf}' \
  | curl -fsS -H "Authorization: Bearer $HCLOUD_TOKEN" -H "Content-Type: application/json" -X POST "$API/zones" --data @- \
  | jq -r '"Created zone \(.zone.name) (id \(.zone.id))"'
"#
        }
    };
    format!(
        "{HEADER}# Generated by exodus: create {domain} at {target} and import its records.\n\
         command -v jq >/dev/null || {{ echo \"jq is required\"; exit 1; }}\n\
         : \"${{{env}:?set {env}}}\"\nDOMAIN={domain}\n{body}"
    )
}

fn verify_script(domain: &str, records: &[Record], nameservers: &[&str]) -> String {
    let mut checks: BTreeSet<(String, String)> = BTreeSet::new();
    for r in records {
        checks.insert((r.name.clone(), r.rtype.clone()));
    }
    let mut s = format!(
        "{HEADER}# Generated by exodus: compare every record on the old and the new nameservers.\n\
         command -v dig >/dev/null || {{ echo \"dig is required (bind-utils / dnsutils)\"; exit 1; }}\n\
         DOMAIN={domain}\nOLD_NS=${{OLD_NS:-$(dig +short NS \"$DOMAIN\" | head -1)}}\nNEW_NS=${{NEW_NS:-{}}}\n\
         echo \"old: $OLD_NS   new: $NEW_NS\"\nfail=0\n\
         check() {{\n  a=$(dig +short \"@$OLD_NS\" \"$1\" \"$2\" | sort)\n  b=$(dig +short \"@$NEW_NS\" \"$1\" \"$2\" | sort)\n\
         \x20 if [[ \"$a\" == \"$b\" ]]; then echo \"  ok   $2 $1\"; else echo \"  DIFF $2 $1\"; diff <(echo \"$a\") <(echo \"$b\") | sed 's/^/       /'; fail=1; fi\n}}\n",
        nameservers[0]
    );
    for (name, rtype) in checks {
        let _ = writeln!(s, "check {name} {rtype}");
    }
    s.push_str("exit $fail\n");
    s
}

// ── plan ─────────────────────────────────────────────────────────────────

fn plan_dns(ctx: &Context) -> Result<Outcome> {
    let vendor = ctx.require_vendor("cloudflare, route53 or google-dns")?;
    if !matches!(vendor.id.as_str(), "cloudflare" | "route53" | "google-dns") {
        bail!(
            "dns-zone supports cloudflare, route53 and google-dns, not {}",
            vendor.id
        );
    }
    let alt = ctx.target();
    let Some(&(target, nameservers, env)) = alt.and_then(|a| TARGETS.iter().find(|t| t.0 == a.id))
    else {
        bail!(
            "{} has no zone importer; choose one of: {}",
            alt.map(|a| a.name.as_str()).unwrap_or("this alternative"),
            TARGETS.iter().map(|t| t.0).collect::<Vec<_>>().join(", ")
        );
    };
    let alt = alt.unwrap();
    let wanted: Vec<String> = ctx
        .param("domain", "")
        .split(',')
        .map(|d| d.trim().trim_end_matches('.').to_lowercase())
        .filter(|d| !d.is_empty())
        .collect();

    let mut o = Outcome::default();
    let mut zones: BTreeMap<String, Vec<Record>> = BTreeMap::new();
    let zone_file = ctx.param("zone-file", "");
    let source;
    if !zone_file.is_empty() {
        let path = ctx.root.join(&zone_file);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        static ORIGIN: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?mi)^\$ORIGIN\s+(\S+)").unwrap());
        let domain = match (wanted.as_slice(), ORIGIN.captures(&text)) {
            ([d], _) => d.clone(),
            ([], Some(c)) => c[1].trim_end_matches('.').to_lowercase(),
            ([], None) => bail!("cannot tell the zone of {zone_file}; pass --set domain=<domain>"),
            _ => bail!("--set zone-file works with a single --set domain"),
        };
        let records =
            parse_zone(&text, &domain, 3600).with_context(|| format!("parsing {zone_file}"))?;
        // Cloudflare marks proxied records in a trailing comment.
        for line in text.lines().filter(|l| l.contains("cf-proxied:true")) {
            if let Some(name) = line.split_whitespace().next() {
                o.notes.push(format!(
                    "{name}: proxied through Cloudflare — the record will now expose your origin; put a CDN (e.g. bunny.net) in front if needed."
                ));
            }
        }
        zones.insert(domain, records);
        source = format!("zone file {zone_file}");
    } else {
        let ex = from_terraform(&vendor.id, ctx.root);
        o.notes.extend(ex.notes);
        zones = ex.zones;
        for d in &wanted {
            zones.entry(d.clone()).or_default();
        }
        if !wanted.is_empty() {
            zones.retain(|d, _| wanted.contains(d));
        }
        source = "Terraform".into();
    }
    if zones.is_empty() {
        bail!("no {} zones found in Terraform; pass --set domain=<domain> (and optionally --set zone-file=<export>)", vendor.name);
    }

    for (domain, mut records) in zones {
        let dir = out_dir(&format!("dns-zone/{domain}"));
        let skipped = records.iter().filter(|r| managed(r, &domain)).count();
        records.retain(|r| !managed(r, &domain));
        let auto_ttl = records.iter().filter(|r| r.ttl < 60).count();
        for r in records.iter_mut().filter(|r| r.ttl < 60) {
            r.ttl = 300; // Cloudflare exports "automatic" as 1
        }
        if auto_ttl > 0 {
            o.notes.push(format!(
                "{domain}: {auto_ttl} record(s) with automatic/very low TTL set to 300."
            ));
        }
        records.sort_by(|a, b| {
            (a.subname(&domain), &a.rtype, &a.rdata).cmp(&(b.subname(&domain), &b.rtype, &b.rdata))
        });
        records.dedup();

        o.changes.push(
            Change::write(
                format!("{dir}/export.sh"),
                export_script(&vendor.id, &domain),
                format!("export the live zone from {}", vendor.name),
            )
            .executable(),
        );
        if records.is_empty() {
            o.notes.push(format!(
                "{domain}: no records known yet. Run {dir}/export.sh, then re-run with --set domain={domain} --set zone-file={dir}/{domain}.exported.zone"
            ));
            continue;
        }
        let header = format!("{domain} — generated by exodus from {source} for {}.\nSOA and apex NS records are managed by the new provider.", alt.name);
        o.changes.push(Change::write(
            format!("{dir}/{domain}.zone"),
            write_zone(&domain, &records, &header),
            format!("{} record(s)", records.len()),
        ));
        let (payload_name, payload, notes) = match target {
            "desec" => {
                let (v, n) = desec_rrsets(&domain, &records);
                ("rrsets.json", Some(v), n)
            }
            "bunny" => {
                let (v, n) = bunny_records(&domain, &records);
                ("records.json", Some(v), n)
            }
            _ => ("", None, vec![]),
        };
        o.notes
            .extend(notes.into_iter().map(|n| format!("{domain}: {n}")));
        if let Some(p) = payload {
            o.changes.push(Change::write(
                format!("{dir}/{payload_name}"),
                serde_json::to_string_pretty(&p)? + "\n",
                format!("{} API payload", alt.name),
            ));
        }
        o.changes.push(
            Change::write(
                format!("{dir}/import.sh"),
                import_script(target, &domain, env),
                format!("create zone at {}", alt.name),
            )
            .executable(),
        );
        o.changes.push(
            Change::write(
                format!("{dir}/verify.sh"),
                verify_script(&domain, &records, nameservers),
                "compare old vs new answers",
            )
            .executable(),
        );
        if skipped > 0 {
            o.notes.push(format!(
                "{domain}: {skipped} SOA/apex NS record(s) omitted — {} creates its own.",
                alt.name
            ));
        }
    }
    let ns = nameservers.join(", ");
    o.notes.extend([
        if source == "Terraform" {
            "Records were read from Terraform; run export.sh to catch records created outside Terraform, then compare.".to_string()
        } else {
            format!("Records were read from the {source}.")
        },
        "24–48 h before cut-over, lower the TTLs at the current provider so the switch propagates quickly.".into(),
        format!("Run import.sh (needs {env}), then verify.sh until every record says ok."),
        "If DNSSEC is enabled, remove the DS record at your registrar first (or do a key rollover), and add the new provider's DS afterwards.".into(),
        format!("Switch the nameservers at your registrar to {ns}; keep the old zone for 48–72 h."),
        format!("Update your Terraform to the {} provider afterwards so DNS stays in code.", alt.name),
    ]);
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testutil::*;
    use super::*;

    #[test]
    fn route53_terraform_to_desec() {
        let dir = copy_sample();
        let o = run("dns-zone", dir.path(), "route53", "desec", &[]).unwrap();
        let get = |suffix: &str| {
            &o.changes
                .iter()
                .find(|c| c.path.ends_with(suffix))
                .unwrap_or_else(|| panic!("{suffix}"))
                .content
        };
        let zone = get("acme.example.zone");
        for want in [
            "@",
            "IN A",
            "203.0.113.10",
            "www",
            "CNAME acme.example.",
            "MX    10 mx1.mail.example.",
            r#""v=spf1 include:_spf.mail.example ~all""#,
        ] {
            assert!(zone.contains(want), "zone missing {want:?}:\n{zone}");
        }
        let rrsets: Value = serde_json::from_str(get("rrsets.json")).unwrap();
        let www = rrsets
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["subname"] == "www")
            .unwrap();
        assert_eq!(www["ttl"], 3600);
        assert!(o.notes.iter().any(|n| n.contains("ALIAS")), "{:?}", o.notes);
        assert!(get("verify.sh").contains("check www.acme.example. CNAME"));
    }

    #[test]
    fn cloudflare_and_google_terraform() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("dns.tf"),
            r#"
resource "cloudflare_zone" "main" {
  zone = "shop.example"
}
resource "cloudflare_record" "apex" {
  zone_id = cloudflare_zone.main.id
  name    = "@"
  type    = "A"
  content = "198.51.100.7"
  proxied = true
  ttl     = 1
}
resource "cloudflare_record" "mx" {
  zone_id  = cloudflare_zone.main.id
  name     = "shop.example"
  type     = "MX"
  content  = "mail.shop.example"
  priority = 5
}
resource "google_dns_managed_zone" "z" {
  name     = "z"
  dns_name = "g.example."
}
resource "google_dns_record_set" "txt" {
  managed_zone = google_dns_managed_zone.z.name
  name         = "txt.${google_dns_managed_zone.z.dns_name}"
  type         = "TXT"
  ttl          = 600
  rrdatas      = [
    "\"hello world\"",
  ]
}
"#,
        )
        .unwrap();
        let cf = from_terraform("cloudflare", dir.path());
        let recs = &cf.zones["shop.example"];
        assert!(recs
            .iter()
            .any(|r| r.rtype == "A" && r.ttl == 300 && r.name == "shop.example."));
        assert!(recs
            .iter()
            .any(|r| r.rtype == "MX" && r.rdata == "5 mail.shop.example."));
        assert!(cf.notes.iter().any(|n| n.contains("proxied")));
        let g = from_terraform("google-dns", dir.path());
        let r = &g.zones["g.example"][0];
        assert_eq!(
            (r.name.as_str(), r.rdata.as_str(), r.ttl),
            ("txt.g.example.", r#""hello world""#, 600)
        );

        let (bunny, _) = bunny_records("shop.example", recs);
        let mx = bunny
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["Type"] == 4)
            .unwrap();
        assert_eq!(
            (
                mx["Priority"].as_u64(),
                mx["Value"].as_str(),
                mx["Name"].as_str()
            ),
            (Some(5), Some("mail.shop.example"), Some(""))
        );
    }

    #[test]
    fn zone_file_input_and_unknown_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("x.zone"), "$ORIGIN x.example.\n@ 3600 IN SOA a. b. 1 2 3 4 5\n@ IN NS ns.cf.\nwww 300 IN A 192.0.2.4\n").unwrap();
        let o = run(
            "dns-zone",
            dir.path(),
            "cloudflare",
            "hetzner",
            &[("zone-file", "x.zone")],
        )
        .unwrap();
        let zone = &o
            .changes
            .iter()
            .find(|c| c.path.ends_with("x.example.zone"))
            .unwrap()
            .content;
        assert!(
            zone.contains("192.0.2.4") && !zone.contains("IN SOA") && !zone.contains("IN NS"),
            "{zone}"
        );
        assert!(o.notes.iter().any(|n| n.contains("omitted")));

        std::fs::write(
            dir.path().join("cf.zone"),
            "$ORIGIN cf.example.\n@ 1 IN A 198.51.100.7 ; cf_tags=cf-proxied:true\n_dmarc 1 IN TXT \"v=DMARC1; p=reject\"\n",
        )
        .unwrap();
        let o = run(
            "dns-zone",
            dir.path(),
            "cloudflare",
            "bunny",
            &[("zone-file", "cf.zone")],
        )
        .unwrap();
        let recs = &o
            .changes
            .iter()
            .find(|c| c.path.ends_with("records.json"))
            .unwrap()
            .content;
        assert!(
            recs.contains("\"Ttl\": 300") && !recs.contains("\"Ttl\": 1,"),
            "{recs}"
        );
        assert!(recs.contains("v=DMARC1; p=reject"), "{recs}");
        assert!(
            o.notes.iter().any(|n| n.contains("proxied")),
            "{:?}",
            o.notes
        );
        assert!(run(
            "dns-zone",
            dir.path(),
            "cloudflare",
            "gcore",
            &[("zone-file", "x.zone")]
        )
        .is_err());
    }
}
