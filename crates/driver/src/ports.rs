//! Listening-port detection from `/proc/net/tcp` and `/proc/net/tcp6`.
//!
//! Shared by drivers that can read those files inside the sandbox. It needs no
//! tools in the image (no `ss`, no `netstat`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ListeningPort {
    pub port: u16,
    /// True if bound to loopback only (127.0.0.0/8 or ::1). Such servers are still
    /// reachable through an in-sandbox forwarder, but worth flagging.
    pub loopback_only: bool,
}

const TCP_LISTEN: &str = "0A";

/// Parse the concatenated contents of `/proc/net/tcp` and `/proc/net/tcp6`.
/// Returns each listening port once, sorted. A port is loopback-only if every
/// socket listening on it is bound to loopback.
pub fn parse_proc_net_tcp(text: &str) -> Vec<ListeningPort> {
    let mut by_port: std::collections::BTreeMap<u16, bool> = Default::default();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // sl local_address rem_address st ...
        if cols.len() < 4 || cols[3] != TCP_LISTEN {
            continue;
        }
        let Some((addr, port)) = cols[1].rsplit_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port, 16) else {
            continue;
        };
        let loopback = is_loopback(addr);
        by_port
            .entry(port)
            .and_modify(|l| *l &= loopback)
            .or_insert(loopback);
    }
    by_port
        .into_iter()
        .map(|(port, loopback_only)| ListeningPort {
            port,
            loopback_only,
        })
        .collect()
}

fn is_loopback(hex: &str) -> bool {
    match hex.len() {
        // IPv4, little-endian per 32-bit word: 127.x.x.x has 0x7F as the last byte.
        8 => hex.ends_with("7F"),
        // IPv6 as four little-endian 32-bit words. ::1 → last word 01000000.
        // IPv4-mapped ::ffff:127.x.x.x → third word 0000FFFF, last word ends 7F.
        32 => {
            hex == "00000000000000000000000001000000"
                || (hex.starts_with("0000000000000000FFFF0000") && hex.ends_with("7F"))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1
   1: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 2
   2: 0100007F:A1B2 0100007F:0BB8 01 00000000:00000000 00:00000000 00000000  1000        0 3
  sl  local_address                         remote_address                        st
   0: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A
   1: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A
   2: 0000000000000000FFFF00000100007F:22B8 00000000000000000000000000000000:0000 0A
";

    #[test]
    fn parses_ipv4_and_ipv6_listeners() {
        let ports = parse_proc_net_tcp(SAMPLE);
        assert_eq!(
            ports,
            vec![
                ListeningPort {
                    port: 3000,
                    loopback_only: false
                }, // 0.0.0.0 and ::
                ListeningPort {
                    port: 5173,
                    loopback_only: true
                }, // 127.0.0.1
                ListeningPort {
                    port: 8080,
                    loopback_only: true
                }, // ::1
                ListeningPort {
                    port: 8888,
                    loopback_only: true
                }, // ::ffff:127.0.0.1
            ]
        );
    }

    #[test]
    fn ignores_established_and_garbage() {
        assert!(parse_proc_net_tcp("garbage\n 0: zz:zz 0 0A\n").is_empty());
    }
}
