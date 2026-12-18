//! A minimal DNS responder for the sandbox.
//!
//! Allowed names resolve to the proxy itself, so the sandbox's connections to them
//! land on the proxy, which routes by SNI or Host. Anything else is NXDOMAIN, so
//! DNS cannot be used to reach, or exfiltrate data to, a resolver outside.
//!
//! Queries come from untrusted code: parsing is bounds-checked, accepts exactly one
//! question, and never follows compression pointers.

use std::net::IpAddr;

pub const TYPE_A: u16 = 1;
pub const TYPE_AAAA: u16 = 28;

const RCODE_FORMERR: u8 = 1;
const RCODE_NXDOMAIN: u8 = 3;
const RCODE_NOTIMP: u8 = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: u16,
    pub name: String,
    pub qtype: u16,
    /// Raw bytes of the question section, echoed in the reply.
    raw_question: Vec<u8>,
    rd: bool,
}

pub fn qtype_name(t: u16) -> String {
    match t {
        TYPE_A => "A".into(),
        TYPE_AAAA => "AAAA".into(),
        5 => "CNAME".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        33 => "SRV".into(),
        65 => "HTTPS".into(),
        n => format!("TYPE{n}"),
    }
}

/// Parse a query. `Err` carries a reply to send (FORMERR/NOTIMP) when one can be
/// formed, or `None` to drop the packet.
pub fn parse_query(pkt: &[u8]) -> Result<Question, Option<Vec<u8>>> {
    if pkt.len() < 12 {
        return Err(None);
    }
    let id = u16::from_be_bytes([pkt[0], pkt[1]]);
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    let qr = flags & 0x8000 != 0;
    let opcode = ((flags >> 11) & 0xf) as u8;
    let rd = flags & 0x0100 != 0;
    if qr {
        return Err(None); // a response: ignore
    }
    let qd = u16::from_be_bytes([pkt[4], pkt[5]]);
    if opcode != 0 {
        return Err(Some(header_only(id, rd, RCODE_NOTIMP)));
    }
    if qd != 1 {
        return Err(Some(header_only(id, rd, RCODE_FORMERR)));
    }
    let mut i = 12;
    let mut labels: Vec<String> = vec![];
    loop {
        let len = *pkt.get(i).ok_or(None)? as usize;
        i += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            // Compression pointers (0xc0) or reserved label types.
            return Err(Some(header_only(id, rd, RCODE_FORMERR)));
        }
        let label = pkt.get(i..i + len).ok_or(None)?;
        i += len;
        labels.push(String::from_utf8_lossy(label).into_owned());
        if labels.iter().map(|l| l.len() + 1).sum::<usize>() > 255 {
            return Err(Some(header_only(id, rd, RCODE_FORMERR)));
        }
    }
    let tail = pkt.get(i..i + 4).ok_or(None)?;
    let qtype = u16::from_be_bytes([tail[0], tail[1]]);
    let raw_question = pkt[12..i + 4].to_vec();
    Ok(Question {
        id,
        name: labels.join("."),
        qtype,
        raw_question,
        rd,
    })
}

fn header(id: u16, rd: bool, rcode: u8, qd: u16, an: u16) -> Vec<u8> {
    let mut flags: u16 = 0x8000 | 0x0080; // QR, RA
    if rd {
        flags |= 0x0100;
    }
    flags |= rcode as u16;
    let mut h = Vec::with_capacity(512);
    h.extend_from_slice(&id.to_be_bytes());
    h.extend_from_slice(&flags.to_be_bytes());
    h.extend_from_slice(&qd.to_be_bytes());
    h.extend_from_slice(&an.to_be_bytes());
    h.extend_from_slice(&0u16.to_be_bytes());
    h.extend_from_slice(&0u16.to_be_bytes());
    h
}

fn header_only(id: u16, rd: bool, rcode: u8) -> Vec<u8> {
    header(id, rd, rcode, 0, 0)
}

/// Reply for an allowed name: an A record pointing at the proxy (AAAA when the
/// proxy listens on IPv6), and an empty NOERROR for every other type.
pub fn answer(q: &Question, proxy: IpAddr, ttl: u32) -> Vec<u8> {
    let rdata: Option<Vec<u8>> = match (q.qtype, proxy) {
        (TYPE_A, IpAddr::V4(a)) => Some(a.octets().to_vec()),
        (TYPE_AAAA, IpAddr::V6(a)) => Some(a.octets().to_vec()),
        _ => None,
    };
    let mut out = header(q.id, q.rd, 0, 1, rdata.is_some() as u16);
    out.extend_from_slice(&q.raw_question);
    if let Some(rdata) = rdata {
        out.extend_from_slice(&[0xc0, 0x0c]); // pointer to the question name
        out.extend_from_slice(&q.qtype.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes()); // IN
        out.extend_from_slice(&ttl.to_be_bytes());
        out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        out.extend_from_slice(&rdata);
    }
    out
}

pub fn nxdomain(q: &Question) -> Vec<u8> {
    let mut out = header(q.id, q.rd, RCODE_NXDOMAIN, 1, 0);
    out.extend_from_slice(&q.raw_question);
    out
}

#[cfg(test)]
pub(crate) fn build_query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
    let mut q = vec![];
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&0x0100u16.to_be_bytes());
    q.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]);
    for l in name.split('.') {
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes());
    q
}

/// Rcode and the A records of a reply (test helper).
#[cfg(test)]
pub(crate) fn parse_reply(r: &[u8]) -> (u8, Vec<std::net::Ipv4Addr>) {
    let rcode = r[3] & 0xf;
    let an = u16::from_be_bytes([r[6], r[7]]);
    let mut i = 12;
    while r[i] != 0 {
        i += r[i] as usize + 1;
    }
    i += 5;
    let mut ips = vec![];
    for _ in 0..an {
        i += 2; // name pointer
        let t = u16::from_be_bytes([r[i], r[i + 1]]);
        let len = u16::from_be_bytes([r[i + 8], r[i + 9]]) as usize;
        i += 10;
        if t == TYPE_A {
            ips.push(std::net::Ipv4Addr::new(r[i], r[i + 1], r[i + 2], r[i + 3]));
        }
        i += len;
    }
    (rcode, ips)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let q = parse_query(&build_query(7, "API.example.com", TYPE_A)).unwrap();
        assert_eq!(q.name, "API.example.com");
        let (rc, ips) = parse_reply(&answer(&q, "10.1.0.2".parse().unwrap(), 30));
        assert_eq!(rc, 0);
        assert_eq!(ips, ["10.1.0.2".parse::<std::net::Ipv4Addr>().unwrap()]);
        let (rc, ips) = parse_reply(&nxdomain(&q));
        assert_eq!((rc, ips.len()), (3, 0));
        let q6 = parse_query(&build_query(8, "a.b", TYPE_AAAA)).unwrap();
        let (rc, ips) = parse_reply(&answer(&q6, "10.1.0.2".parse().unwrap(), 30));
        assert_eq!((rc, ips.len()), (0, 0));
    }

    #[test]
    fn hostile_packets() {
        assert_eq!(parse_query(&[]), Err(None));
        assert_eq!(parse_query(&[0; 11]), Err(None));
        // Truncated name.
        let mut p = build_query(1, "abc.de", TYPE_A);
        p.truncate(15);
        assert_eq!(parse_query(&p), Err(None));
        // Compression pointer in the question.
        let mut p = build_query(1, "x", TYPE_A);
        p[12] = 0xc0;
        assert!(matches!(parse_query(&p), Err(Some(_))));
        // Two questions.
        let mut p = build_query(1, "x", TYPE_A);
        p[5] = 2;
        assert!(matches!(parse_query(&p), Err(Some(_))));
        // A response, not a query.
        let mut p = build_query(1, "x", TYPE_A);
        p[2] |= 0x80;
        assert_eq!(parse_query(&p), Err(None));
        // Overlong name.
        let long = vec!["a".repeat(63); 5].join(".");
        assert!(matches!(
            parse_query(&build_query(1, &long, TYPE_A)),
            Err(Some(_))
        ));
        // Random bytes never panic.
        let mut seed = 0x9e3779b97f4a7c15u64;
        for _ in 0..20000 {
            let len = (seed % 64) as usize;
            let mut b = Vec::with_capacity(len);
            for _ in 0..len {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                b.push(seed as u8);
            }
            let _ = parse_query(&b);
        }
    }
}
