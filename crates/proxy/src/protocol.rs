//! The control protocol between the daemon and a proxy: JSON, one message per line.
//!
//! The daemon writes [`ToProxy`] messages to the proxy's stdin; the proxy writes
//! [`FromProxy`] messages to stdout. The runtime carries the two streams (for
//! Docker, an attach to the sidecar container), so no port is exposed for control
//! and nothing secret is stored in the container's configuration.

use std::fmt;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// Bumped on any incompatible change. The daemon refuses a proxy that speaks
/// another version.
pub const PROTOCOL: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToProxy {
    /// Ask the proxy to identify itself (the daemon may attach after the first hello).
    Hello,
    Config(Box<Config>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FromProxy {
    /// First line the proxy writes.
    Hello {
        protocol: u32,
        version: String,
    },
    /// A config generation is in force.
    Ready {
        generation: u64,
    },
    Event(Event),
    Error {
        message: String,
    },
}

/// Everything the proxy enforces. Replaced as a whole on every update.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// Increases with every config the daemon sends.
    pub generation: u64,
    pub listen: Listen,
    pub egress: Egress,
    #[serde(default)]
    pub secrets: Vec<Secret>,
    /// CA that signs certificates for hosts with secrets bound to them. Required
    /// when `secrets` is not empty.
    #[serde(default)]
    pub ca: Option<Ca>,
    /// Extra roots to trust for upstream TLS, PEM. Only set by tests.
    #[serde(default)]
    pub extra_upstream_roots_pem: Option<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("generation", &self.generation)
            .field("listen", &self.listen)
            .field("egress", &self.egress)
            .field("secrets", &self.secrets)
            .field("ca", &self.ca.as_ref().map(|_| "<ca>"))
            .finish()
    }
}

/// Where the proxy listens. `ip` is also what its DNS answers for allowed names,
/// so a sandbox reaches allowed hosts transparently, without proxy settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listen {
    pub ip: IpAddr,
    #[serde(default = "default_dns")]
    pub dns_port: u16,
    #[serde(default = "default_http")]
    pub http_port: u16,
    #[serde(default = "default_https")]
    pub https_port: u16,
}

fn default_dns() -> u16 {
    53
}
fn default_http() -> u16 {
    80
}
fn default_https() -> u16 {
    443
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Egress {
    /// `network.egress.default: allow`.
    pub default_allow: bool,
    /// Host patterns (`api.example.com`, `*.example.com`).
    pub allow: Vec<String>,
    /// `network.egress.privateNetworks: allow`: permit upstream addresses in
    /// private ranges (RFC 1918, ULA, CGNAT). Loopback, link-local (cloud metadata)
    /// and unspecified addresses are always refused.
    #[serde(default)]
    pub private_networks: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secret {
    pub name: String,
    /// What the sandbox sees, e.g. `agp_placeholder_…`.
    pub placeholder: String,
    /// The real value. Never logged, never sent anywhere but `hosts`.
    pub value: String,
    pub hosts: Vec<String>,
    pub inject: Inject,
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secret")
            .field("name", &self.name)
            .field("placeholder", &self.placeholder)
            .field("value", &"<redacted>")
            .field("hosts", &self.hosts)
            .field("inject", &self.inject)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inject {
    pub headers: bool,
    pub query: bool,
    pub body: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ca {
    pub cert_pem: String,
    pub key_pem: String,
}

/// One log entry. Never contains a secret value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Event {
    /// A DNS query from the sandbox.
    Dns {
        name: String,
        qtype: String,
        allowed: bool,
        rule: String,
    },
    /// A TLS connection that was tunnelled or refused before any HTTP was seen.
    Tls {
        host: Option<String>,
        allowed: bool,
        rule: String,
        /// `tunnel` (not decrypted) or `inspect` (decrypted to swap secrets).
        mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_up: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bytes_down: Option<u64>,
    },
    /// An HTTP request the proxy could see (plain HTTP, or an inspected TLS host).
    Http {
        host: String,
        method: String,
        /// Path without the query string, which may carry tokens.
        path: String,
        allowed: bool,
        rule: String,
        status: Option<u16>,
        /// Names of secrets swapped into this request. Never values.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secrets: Vec<String>,
    },
    /// Something the daemon should surface (e.g. a body too large to substitute).
    Warning { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_values() {
        let s = Secret {
            name: "K".into(),
            placeholder: "agp_placeholder_x".into(),
            value: "sk-REAL".into(),
            hosts: vec![],
            inject: Inject {
                headers: true,
                query: false,
                body: false,
            },
        };
        let c = Config {
            generation: 1,
            listen: Listen {
                ip: "10.0.0.2".parse().unwrap(),
                dns_port: 53,
                http_port: 80,
                https_port: 443,
            },
            egress: Egress {
                default_allow: false,
                allow: vec![],
                private_networks: false,
            },
            secrets: vec![s],
            ca: Some(Ca {
                cert_pem: "CERT".into(),
                key_pem: "KEY-REAL".into(),
            }),
            extra_upstream_roots_pem: None,
        };
        let d = format!("{c:?}");
        assert!(!d.contains("sk-REAL") && !d.contains("KEY-REAL"), "{d}");
    }

    #[test]
    fn wire_format() {
        let line = serde_json::to_string(&FromProxy::Event(Event::Dns {
            name: "example.com".into(),
            qtype: "A".into(),
            allowed: false,
            rule: "default deny".into(),
        }))
        .unwrap();
        assert_eq!(
            line,
            r#"{"type":"event","kind":"dns","name":"example.com","qtype":"A","allowed":false,"rule":"default deny"}"#
        );
    }
}
