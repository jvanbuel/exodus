//! Minimal RFC 1035 zone-file parsing and writing.

use std::fmt::Write as _;

use anyhow::{bail, Result};

/// One resource record with an absolute (lowercase, dot-terminated) owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub ttl: u32,
    pub rtype: String,
    /// Presentation-format RDATA with domain names fully qualified.
    pub rdata: String,
}

impl Record {
    /// Owner relative to `origin` (`""` for the apex).
    pub fn subname(&self, origin: &str) -> String {
        let origin = fqdn(origin);
        if self.name == origin {
            String::new()
        } else {
            self.name
                .strip_suffix(&format!(".{origin}"))
                .unwrap_or(&self.name)
                .to_string()
        }
    }
}

/// Lowercase and ensure a trailing dot.
pub fn fqdn(name: &str) -> String {
    let n = name.trim().to_lowercase();
    if n.ends_with('.') {
        n
    } else {
        format!("{n}.")
    }
}

fn qualify(name: &str, origin: &str) -> String {
    match name {
        "@" => fqdn(origin),
        n if n.ends_with('.') => n.to_lowercase(),
        n => format!("{}.{}", n.to_lowercase(), fqdn(origin)),
    }
}

fn parse_ttl(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    // BIND units: 1h30m, 2d, 1w …
    let (mut total, mut num) = (0u32, String::new());
    for c in s.to_lowercase().chars() {
        if c.is_ascii_digit() {
            num.push(c);
            continue;
        }
        let mult = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            'w' => 604800,
            _ => return None,
        };
        total = total.checked_add(num.parse::<u32>().ok()?.checked_mul(mult)?)?;
        num.clear();
    }
    num.is_empty().then_some(total)
}

/// Strip a `;` comment that is not inside a quoted string.
fn strip_comment(line: &str) -> &str {
    let (mut in_q, mut esc) = (false, false);
    for (i, c) in line.char_indices() {
        match c {
            _ if esc => esc = false,
            '\\' => esc = true,
            '"' => in_q = !in_q,
            ';' if !in_q => return &line[..i],
            _ => {}
        }
    }
    line
}

/// Split into tokens, keeping quoted strings (with their quotes) intact.
fn tokenize(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let (mut in_q, mut esc) = (false, false);
    for c in s.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' => {
                cur.push(c);
                esc = true;
            }
            '"' => {
                cur.push(c);
                in_q = !in_q;
            }
            c if c.is_whitespace() && !in_q => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Qualify the domain-name fields of an RDATA token list.
fn qualify_rdata(rtype: &str, mut t: Vec<String>, origin: &str) -> Vec<String> {
    let idx = match rtype {
        "CNAME" | "NS" | "PTR" | "DNAME" => Some(0),
        "MX" => Some(1),
        "SRV" => Some(3),
        _ => None,
    };
    if let Some(i) = idx {
        if let Some(v) = t.get_mut(i) {
            *v = qualify(v, origin);
        }
    }
    t
}

/// Parse a zone file. `origin` is the initial `$ORIGIN`.
pub fn parse_zone(text: &str, origin: &str, default_ttl: u32) -> Result<Vec<Record>> {
    let mut origin = fqdn(origin);
    let mut ttl = default_ttl;
    let mut last_owner: Option<String> = None;
    let mut out = vec![];
    let mut pending = String::new();
    let mut pending_blank_owner = false;
    let mut depth = 0i32;
    for (lineno, raw) in text.lines().enumerate() {
        let line = strip_comment(raw);
        if depth == 0 {
            if line.trim().is_empty() {
                continue;
            }
            pending_blank_owner = line.starts_with([' ', '\t']);
        }
        for c in line.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
        }
        pending.push(' ');
        pending.push_str(&line.replace(['(', ')'], " "));
        if depth > 0 {
            continue;
        }
        let toks = tokenize(&std::mem::take(&mut pending));
        if toks.is_empty() {
            continue;
        }
        match toks[0].to_uppercase().as_str() {
            "$ORIGIN" => {
                origin = fqdn(toks.get(1).map(String::as_str).unwrap_or(&origin));
                continue;
            }
            "$TTL" => {
                ttl = toks.get(1).and_then(|t| parse_ttl(t)).unwrap_or(ttl);
                continue;
            }
            "$INCLUDE" => bail!("line {}: $INCLUDE is not supported", lineno + 1),
            _ => {}
        }
        let mut i = 0;
        let owner = if pending_blank_owner {
            match &last_owner {
                Some(o) => o.clone(),
                None => bail!("line {}: record without owner", lineno + 1),
            }
        } else {
            i = 1;
            qualify(&toks[0], &origin)
        };
        let mut rec_ttl = ttl;
        for _ in 0..2 {
            match toks.get(i) {
                Some(t) if matches!(t.to_uppercase().as_str(), "IN" | "CH" | "HS") => i += 1,
                Some(t)
                    if t.starts_with(|c: char| c.is_ascii_digit()) && parse_ttl(t).is_some() =>
                {
                    rec_ttl = parse_ttl(t).unwrap();
                    i += 1;
                }
                _ => {}
            }
        }
        let Some(rtype) = toks.get(i).map(|t| t.to_uppercase()) else {
            bail!("line {}: missing record type", lineno + 1)
        };
        let rdata = qualify_rdata(&rtype, toks[i + 1..].to_vec(), &origin);
        if rdata.is_empty() {
            bail!("line {}: {rtype} record without data", lineno + 1);
        }
        last_owner = Some(owner.clone());
        out.push(Record {
            name: owner,
            ttl: rec_ttl,
            rtype,
            rdata: rdata.join(" "),
        });
    }
    Ok(out)
}

/// Quote a TXT value (splitting into 255-byte strings) unless already quoted.
pub fn quote_txt(v: &str) -> String {
    let v = v.trim();
    if v.starts_with('"') {
        return v.to_string();
    }
    let esc = v.replace('\\', "\\\\").replace('"', "\\\"");
    let chars: Vec<char> = esc.chars().collect();
    chars
        .chunks(255)
        .map(|c| format!("\"{}\"", c.iter().collect::<String>()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Join and unescape the character-strings of a TXT RDATA.
pub fn unquote_txt(rdata: &str) -> String {
    let mut out = String::new();
    for t in tokenize(rdata) {
        let inner = t
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(&t);
        let mut esc = false;
        for c in inner.chars() {
            if esc {
                out.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else {
                out.push(c);
            }
        }
    }
    out
}

/// Render records as a zone file relative to `origin`.
pub fn write_zone(origin: &str, records: &[Record], header: &str) -> String {
    let origin = fqdn(origin);
    let mut b = String::new();
    for l in header.lines() {
        let _ = writeln!(b, "; {l}");
    }
    let _ = writeln!(b, "$ORIGIN {origin}");
    let width = records
        .iter()
        .map(|r| r.subname(&origin).len().max(1))
        .max()
        .unwrap_or(1)
        .min(40);
    for r in records {
        let sub = r.subname(&origin);
        let owner = if sub.is_empty() { "@".to_string() } else { sub };
        let _ = writeln!(
            b,
            "{owner:<width$} {:>6} IN {:<5} {}",
            r.ttl, r.rtype, r.rdata
        );
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZONE: &str = r#"
$ORIGIN example.com.
$TTL 1h
@   IN SOA ns1.example.com. hostmaster.example.com. (
        2024010101 ; serial
        7200 3600 1209600 300 )
    IN  NS  ns1.cloudflare.com.
@ 300 IN A 192.0.2.1
        IN AAAA 2001:db8::1
www     CNAME @
mail    IN 600 MX 10 mx1
_sip._tcp SRV 10 60 5060 sip
txt     TXT "v=spf1 include:_spf.example.net ~all" ; trailing comment
semi    TXT "a;b" "c"
other.example.org. 120 IN CNAME target.example.net.
"#;

    #[test]
    fn parses_bind_zone() {
        let r = parse_zone(ZONE, "ignored.", 3600).unwrap();
        let find = |n: &str, t: &str| {
            r.iter()
                .find(|x| x.name == n && x.rtype == t)
                .unwrap_or_else(|| panic!("{n} {t}"))
        };
        assert_eq!(find("example.com.", "SOA").rdata.split(' ').count(), 7);
        assert_eq!(find("example.com.", "NS").ttl, 3600);
        assert_eq!(find("example.com.", "A").ttl, 300);
        assert_eq!(find("example.com.", "AAAA").rdata, "2001:db8::1"); // inherited owner
        assert_eq!(find("www.example.com.", "CNAME").rdata, "example.com.");
        assert_eq!(find("mail.example.com.", "MX").rdata, "10 mx1.example.com.");
        assert_eq!(find("mail.example.com.", "MX").ttl, 600);
        assert_eq!(
            find("_sip._tcp.example.com.", "SRV").rdata,
            "10 60 5060 sip.example.com."
        );
        assert_eq!(
            find("txt.example.com.", "TXT").rdata,
            r#""v=spf1 include:_spf.example.net ~all""#
        );
        assert_eq!(find("semi.example.com.", "TXT").rdata, r#""a;b" "c""#);
        assert_eq!(find("other.example.org.", "CNAME").ttl, 120);
    }

    #[test]
    fn txt_quoting_roundtrip() {
        let long = "x".repeat(300);
        let q = quote_txt(&long);
        assert_eq!(q.matches('"').count(), 4);
        assert_eq!(unquote_txt(&q), long);
        assert_eq!(unquote_txt(r#""say \"hi\"" "!""#), r#"say "hi"!"#);
    }

    #[test]
    fn writes_and_reparses() {
        let r = parse_zone(ZONE, "example.com.", 3600).unwrap();
        let text = write_zone("example.com", &r, "test");
        assert_eq!(parse_zone(&text, "example.com.", 3600).unwrap(), r);
    }
}
