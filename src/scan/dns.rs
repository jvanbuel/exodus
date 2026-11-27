//! A tiny DNS client for MX / NS lookups (no async runtime needed).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use super::{Collector, Evidence, Kind, Matcher, Resolver};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordType {
    Mx,
    Ns,
}

impl RecordType {
    fn code(self) -> u16 {
        match self {
            RecordType::Mx => 15,
            RecordType::Ns => 2,
        }
    }
}

/// Fallback resolver: Quad9 (a Swiss non-profit).
const FALLBACK: &str = "9.9.9.9:53";

fn nameserver() -> SocketAddr {
    std::fs::read_to_string("/etc/resolv.conf")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                let ip = l.trim().strip_prefix("nameserver")?.trim();
                let ip = ip.split('%').next()?; // strip IPv6 zone
                ip.parse::<std::net::IpAddr>()
                    .ok()
                    .map(|ip| SocketAddr::new(ip, 53))
            })
        })
        .unwrap_or_else(|| FALLBACK.to_socket_addrs().unwrap().next().unwrap())
}

pub(crate) fn build_query(id: u16, name: &str, t: RecordType) -> Vec<u8> {
    let mut q = Vec::with_capacity(32 + name.len());
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]); // RD, 1 question
    for label in name
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
    {
        q.push(label.len().min(63) as u8);
        q.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    q.push(0);
    q.extend_from_slice(&t.code().to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes()); // IN
    q
}

fn read_name(msg: &[u8], mut pos: usize) -> Result<(String, usize)> {
    let mut labels = vec![];
    let mut end = None;
    for _ in 0..128 {
        let len = *msg.get(pos).ok_or_else(|| anyhow!("truncated name"))? as usize;
        if len & 0xC0 == 0xC0 {
            let lo = *msg
                .get(pos + 1)
                .ok_or_else(|| anyhow!("truncated pointer"))? as usize;
            end.get_or_insert(pos + 2);
            pos = ((len & 0x3F) << 8) | lo;
            continue;
        }
        if len == 0 {
            return Ok((labels.join("."), end.unwrap_or(pos + 1)));
        }
        let label = msg
            .get(pos + 1..pos + 1 + len)
            .ok_or_else(|| anyhow!("truncated label"))?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos += 1 + len;
    }
    bail!("name compression loop")
}

fn u16_at(msg: &[u8], pos: usize) -> Result<u16> {
    msg.get(pos..pos + 2)
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or_else(|| anyhow!("truncated message"))
}

/// Parse answers of type `t` from a DNS response.
pub(crate) fn parse_response(msg: &[u8], id: u16, t: RecordType) -> Result<Vec<String>> {
    if msg.len() < 12 || u16_at(msg, 0)? != id {
        bail!("invalid DNS response");
    }
    let rcode = msg[3] & 0x0F;
    if rcode == 3 {
        bail!("domain does not exist");
    } else if rcode != 0 {
        bail!("DNS error (rcode {rcode})");
    }
    let (qd, an) = (u16_at(msg, 4)?, u16_at(msg, 6)?);
    let mut pos = 12;
    for _ in 0..qd {
        pos = read_name(msg, pos)?.1 + 4;
    }
    let mut out = vec![];
    for _ in 0..an {
        pos = read_name(msg, pos)?.1;
        let rtype = u16_at(msg, pos)?;
        let rdlen = u16_at(msg, pos + 8)? as usize;
        let rdata = pos + 10;
        if rtype == t.code() {
            let start = if t == RecordType::Mx {
                rdata + 2
            } else {
                rdata
            };
            out.push(read_name(msg, start)?.0);
        }
        pos = rdata + rdlen;
    }
    Ok(out)
}

/// Look up MX or NS records for `name`.
pub fn lookup(name: &str, t: RecordType) -> Result<Vec<String>> {
    let server = nameserver();
    let id = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .subsec_nanos()
        & 0xFFFF) as u16;
    let query = build_query(id, name, t);
    let bind = if server.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let sock = UdpSocket::bind(bind)?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    sock.send_to(&query, server)?;
    let mut buf = [0u8; 4096];
    let n = sock.recv(&mut buf)?;
    if n > 2 && buf[2] & 0x02 != 0 {
        // Truncated: retry over TCP.
        let mut tcp = TcpStream::connect_timeout(&server, Duration::from_secs(3))?;
        tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
        tcp.write_all(&(query.len() as u16).to_be_bytes())?;
        tcp.write_all(&query)?;
        let mut len = [0u8; 2];
        tcp.read_exact(&mut len)?;
        let mut msg = vec![0u8; u16::from_be_bytes(len) as usize];
        tcp.read_exact(&mut msg)?;
        return parse_response(&msg, id, t);
    }
    parse_response(&buf[..n], id, t)
}

pub(crate) fn scan_domain(
    domain: &str,
    resolve: &Resolver,
    m: &Matcher,
    col: &mut Collector,
) -> Vec<String> {
    let domain = domain.trim().trim_end_matches('.').to_lowercase();
    let mut warns = vec![];
    match resolve(&domain, RecordType::Mx) {
        Err(e) => warns.push(format!("MX lookup for {domain}: {e}")),
        Ok(hosts) => {
            for h in hosts {
                let h = h.trim_end_matches('.').to_lowercase();
                for (s, v) in &m.mx {
                    if h == *s || h.ends_with(&format!(".{s}")) {
                        col.add(v, Evidence::new(Kind::Dns, format!("{domain} MX {h}")));
                    }
                }
            }
        }
    }
    match resolve(&domain, RecordType::Ns) {
        Err(e) => warns.push(format!("NS lookup for {domain}: {e}")),
        Ok(hosts) => {
            for h in hosts {
                let h = h.trim_end_matches('.').to_lowercase();
                for (s, v) in &m.ns {
                    if h.contains(s.as_str()) {
                        col.add(v, Evidence::new(Kind::Dns, format!("{domain} NS {h}")));
                    }
                }
            }
        }
    }
    warns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compressed_mx_response() {
        let q = build_query(0xBEEF, "example.com", RecordType::Mx);
        let mut msg = q.clone();
        msg[2] = 0x81;
        msg[3] = 0x80; // response, no error
        msg[7] = 1; // one answer
        msg.extend_from_slice(&[0xC0, 12]); // name → offset 12
        msg.extend_from_slice(&[0, 15, 0, 1, 0, 0, 0, 60]);
        let rdata: Vec<u8> = [
            &[0u8, 10][..],
            &[5],
            b"aspmx",
            &[1],
            b"l",
            &[6],
            b"google",
            &[0xC0, 20],
        ]
        .concat();
        msg.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        msg.extend_from_slice(&rdata);
        // offset 20 = "com" label inside the question ("\x07example\x03com")
        let got = parse_response(&msg, 0xBEEF, RecordType::Mx).unwrap();
        assert_eq!(got, vec!["aspmx.l.google.com"]);
    }
}
