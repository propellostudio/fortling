//! Egress decisions: which hosts, which upstream addresses, which secrets.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use fortling_hostmatch::matches;

use crate::protocol::{Config, Secret};

/// The outcome of a host check, with the rule that decided it (for the log and
/// for "allow this host" in the app).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub allowed: bool,
    pub rule: String,
}

/// Normalise a hostname from SNI, a Host header or a DNS query. Returns `None` for
/// anything that is not a plausible DNS name (IP literals included: allow rules are
/// names, and an IP literal would bypass DNS-based checks).
pub fn normalize_host(raw: &str) -> Option<String> {
    let h = raw.strip_suffix('.').unwrap_or(raw).to_ascii_lowercase();
    if h.is_empty() || h.len() > 253 || h.parse::<IpAddr>().is_ok() {
        return None;
    }
    let ok = h.split('.').all(|l| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    });
    ok.then_some(h)
}

pub fn host_decision(cfg: &Config, host: &str) -> Decision {
    let Some(h) = normalize_host(host) else {
        return Decision {
            allowed: false,
            rule: "not a hostname".into(),
        };
    };
    if let Some(p) = cfg.egress.allow.iter().find(|p| matches(p, &h)) {
        return Decision {
            allowed: true,
            rule: format!("network.egress.allow: {p}"),
        };
    }
    if cfg.egress.default_allow {
        return Decision {
            allowed: true,
            rule: "network.egress.default: allow".into(),
        };
    }
    Decision {
        allowed: false,
        rule: "network.egress.default: deny (no allow rule matches)".into(),
    }
}

/// Secrets whose real value may be sent to `host`.
pub fn secrets_for<'a>(cfg: &'a Config, host: &str) -> Vec<&'a Secret> {
    let Some(h) = normalize_host(host) else {
        return vec![];
    };
    cfg.secrets
        .iter()
        .filter(|s| s.hosts.iter().any(|p| matches(p, &h)))
        .collect()
}

/// May the proxy connect to this upstream address? Loopback, link-local (incl.
/// cloud metadata at 169.254.169.254), unspecified, multicast and broadcast are
/// always refused; private ranges only with `privateNetworks: allow`.
pub fn upstream_ip_allowed(ip: IpAddr, private_networks: bool) -> Result<(), String> {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };
    let (always, private) = match ip {
        IpAddr::V4(a) => (v4_always_blocked(a), v4_private(a)),
        IpAddr::V6(a) => (v6_always_blocked(a), v6_private(a)),
    };
    if always {
        return Err(format!(
            "upstream address {ip} is loopback, link-local or reserved"
        ));
    }
    if private && !private_networks {
        return Err(format!(
            "upstream address {ip} is private (network.egress.privateNetworks: deny)"
        ));
    }
    Ok(())
}

fn v4_always_blocked(a: Ipv4Addr) -> bool {
    a.is_loopback()
        || a.is_link_local()
        || a.is_unspecified()
        || a.is_multicast()
        || a.is_broadcast()
        || a.octets()[0] == 0
        || a.octets()[0] >= 240
}

fn v4_private(a: Ipv4Addr) -> bool {
    let o = a.octets();
    a.is_private()
        || (o[0] == 100 && (64..128).contains(&o[1])) // CGNAT 100.64/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0/24
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
}

fn v6_always_blocked(a: Ipv6Addr) -> bool {
    let s = a.segments();
    a.is_loopback()
        || a.is_unspecified()
        || a.is_multicast()
        || (s[0] & 0xffc0) == 0xfe80 // link-local
        || (s[0] == 0x64 && s[1] == 0xff9b) // NAT64 can reach v4 anything
        || a.to_ipv4().is_some() // v4-compatible
}

fn v6_private(a: Ipv6Addr) -> bool {
    (a.segments()[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::*;

    fn cfg(default_allow: bool, allow: &[&str]) -> Config {
        Config {
            generation: 1,
            listen: Listen {
                ip: "10.0.0.2".parse().unwrap(),
                dns_port: 53,
                http_port: 80,
                https_port: 443,
            },
            egress: Egress {
                default_allow,
                allow: allow.iter().map(|s| s.to_string()).collect(),
                private_networks: false,
            },
            secrets: vec![Secret {
                name: "K".into(),
                placeholder: "agp_placeholder_k".into(),
                value: "real".into(),
                hosts: vec!["api.example.com".into()],
                inject: Inject {
                    headers: true,
                    query: false,
                    body: false,
                },
            }],
            ca: None,
            extra_upstream_roots_pem: None,
        }
    }

    #[test]
    fn host_rules() {
        let c = cfg(false, &["api.example.com", "*.npmjs.org"]);
        assert!(host_decision(&c, "API.example.com.").allowed);
        assert!(host_decision(&c, "registry.npmjs.org").allowed);
        assert_eq!(
            host_decision(&c, "registry.npmjs.org").rule,
            "network.egress.allow: *.npmjs.org"
        );
        assert!(!host_decision(&c, "npmjs.org").allowed);
        assert!(!host_decision(&c, "example.com").allowed);
        assert!(!host_decision(&c, "1.2.3.4").allowed);
        assert!(!host_decision(&c, "a..b").allowed);
        assert!(!host_decision(&c, "evil.com\0api.example.com").allowed);
        assert!(host_decision(&cfg(true, &[]), "anything.org").allowed);
    }

    #[test]
    fn secret_binding() {
        let c = cfg(true, &[]);
        assert_eq!(secrets_for(&c, "api.example.com").len(), 1);
        assert!(secrets_for(&c, "x.api.example.com").is_empty());
        assert!(secrets_for(&c, "evil.com").is_empty());
    }

    #[test]
    fn upstream_ranges() {
        let ok = |s: &str, p| upstream_ip_allowed(s.parse().unwrap(), p).is_ok();
        assert!(ok("93.184.215.14", false));
        assert!(ok("2606:2800:21f:cb07:6820:80da:af6b:8b2c", false));
        for always in [
            "127.0.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "255.255.255.255",
            "::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
            "224.0.0.1",
        ] {
            assert!(!ok(always, false), "{always}");
            assert!(!ok(always, true), "{always} even with privateNetworks");
        }
        for private in [
            "10.1.2.3",
            "172.17.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "fd00::1",
        ] {
            assert!(!ok(private, false), "{private}");
            assert!(ok(private, true), "{private}");
        }
    }
}
