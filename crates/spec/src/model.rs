//! The typed, fully-resolved spec that the daemon reconciles against.

use std::time::Duration;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::merge::Resolved;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedSpec {
    pub version: u32,
    pub preset: Preset,
    pub agent: Agent,
    pub runtime: Runtime,
    pub workspace: Workspace,
    pub network: Network,
    #[serde(default)]
    pub secrets: IndexMap<String, Secret>,
    pub preview: Preview,
    #[serde(default, skip_serializing_if = "Github::is_unset")]
    pub github: Github,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Github {
    /// `owner/name` on github.com.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

impl Github {
    pub fn is_unset(&self) -> bool {
        self.repository.is_none()
    }
}

/// Whether `s` is an `owner/name` repository on github.com. The value goes into a
/// keychain reference and a URL path, so it is checked strictly.
pub fn valid_repository(s: &str) -> bool {
    let Some((owner, name)) = s.split_once('/') else {
        return false;
    };
    let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    (1..=39).contains(&owner.len())
        && owner.starts_with(|c: char| c.is_ascii_alphanumeric())
        && owner.chars().all(word)
        && (1..=100).contains(&name.len())
        && name != "."
        && name != ".."
        && name.chars().all(|c| word(c) || c == '.')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    Strict,
    Standard,
    Open,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub name: String,
    pub command: Vec<String>,
    /// Exact CLI version to install; `None`: the version currently installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub env: IndexMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runtime {
    pub driver: String,
    pub isolation: Isolation,
    pub image: String,
    pub resources: Resources,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    Container,
    Gvisor,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    pub cpus: f64,
    pub memory: String,
    pub timeout: String,
}

impl Resources {
    /// Memory limit in bytes.
    pub fn memory_bytes(&self) -> Result<u64, Error> {
        parse_quantity(&self.memory)
    }

    /// Session timeout.
    pub fn timeout_duration(&self) -> Result<Duration, Error> {
        parse_duration(&self.timeout)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub mount: String,
    pub readonly: Vec<String>,
    pub protected: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    pub egress: Egress,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Egress {
    pub default: EgressDefault,
    /// May allowed hosts resolve to private addresses? Same deny/allow values.
    #[serde(rename = "privateNetworks")]
    pub private_networks: EgressDefault,
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EgressDefault {
    Deny,
    Allow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub from: String,
    pub hosts: Vec<String>,
    pub inject: Inject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inject {
    pub headers: bool,
    pub query: bool,
    pub body: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    pub ports: PreviewPorts,
    #[serde(rename = "rewriteHost")]
    pub rewrite_host: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PreviewPorts {
    Auto(AutoTag),
    List(Vec<PreviewPort>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutoTag {
    Auto,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PreviewPort {
    Port(u16),
    Detailed {
        port: u16,
        #[serde(
            rename = "rewriteHost",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        rewrite_host: Option<bool>,
    },
}

impl PreviewPort {
    pub fn port(&self) -> u16 {
        match self {
            PreviewPort::Port(p) | PreviewPort::Detailed { port: p, .. } => *p,
        }
    }
}

impl ResolvedSpec {
    /// Build the typed model from a merged document and run the semantic checks
    /// that JSON Schema cannot express. Returns non-fatal warnings alongside.
    pub fn from_resolved(r: &Resolved) -> Result<(Self, Vec<String>), Error> {
        let spec: ResolvedSpec =
            serde_json::from_value(r.value.clone()).map_err(|e| Error::Invalid(e.to_string()))?;
        let mut warnings = spec.check()?;
        warnings.extend(weakened_preset(r));
        Ok((spec, warnings))
    }

    fn check(&self) -> Result<Vec<String>, Error> {
        let mut warnings = vec![];
        self.runtime.resources.memory_bytes()?;
        self.runtime.resources.timeout_duration()?;
        if self.agent.name == "custom" && self.agent.version.is_some() {
            return Err(Error::Invalid(
                "agent.version applies to known agents, not 'custom' (install it in your image)"
                    .into(),
            ));
        }
        if self.agent.name == "custom" && self.agent.command.is_empty() {
            return Err(Error::Invalid(
                "agent 'custom' requires agent.command".into(),
            ));
        }
        if let Some(r) = &self.github.repository
            && !valid_repository(r)
        {
            return Err(Error::Invalid(format!(
                "github.repository '{r}' is not an owner/name repository"
            )));
        }
        let deny = self.network.egress.default == EgressDefault::Deny;
        for (name, s) in &self.secrets {
            if s.hosts.is_empty() {
                warnings.push(format!(
                    "secret {name} has no hosts: its real value will never be sent anywhere"
                ));
            }
            for h in &s.hosts {
                if deny && !crate::host_matches_any(h, &self.network.egress.allow) {
                    warnings.push(format!(
                        "secret {name} is bound to {h}, which network.egress.allow does not permit"
                    ));
                }
            }
            if self.agent.env.contains_key(name) {
                return Err(Error::Invalid(format!(
                    "{name} is both a secret and a plain agent.env variable"
                )));
            }
        }
        if !deny && !self.network.egress.allow.is_empty() {
            warnings
                .push("network.egress.default is 'allow', so the allow list has no effect".into());
        }
        if self.workspace.protected.is_empty() {
            warnings.push(
                "workspace.protected is empty: the agent can write files the host may execute (e.g. .git/hooks)"
                    .into(),
            );
        }
        Ok(warnings)
    }
}

/// Warn when a later layer overrides a security-relevant preset value with a
/// weaker one, so `preset: strict` cannot be silently undone further down.
fn weakened_preset(r: &Resolved) -> Vec<String> {
    let Some(preset) = crate::presets::load(&r.preset) else {
        return vec![];
    };
    let mut out = vec![];
    for (ptr, weaker) in [
        ("/runtime/isolation", "container"),
        ("/network/egress/default", "allow"),
        ("/network/egress/privateNetworks", "allow"),
    ] {
        let from_preset = preset.pointer(ptr);
        let now = r.value.pointer(ptr);
        if now.and_then(serde_json::Value::as_str) == Some(weaker)
            && now != from_preset
            && let Some(o) = r.origin(ptr)
        {
            out.push(format!(
                "{ptr} is '{weaker}' ({}), weaker than preset {}",
                o.layer, r.preset
            ));
        }
    }
    let preset_protected: Vec<&serde_json::Value> = preset
        .pointer("/workspace/protected")
        .and_then(serde_json::Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let now = r
        .value
        .pointer("/workspace/protected")
        .and_then(serde_json::Value::as_array);
    if let Some(now) = now {
        let dropped: Vec<String> = preset_protected
            .iter()
            .filter(|p| !now.contains(p))
            .filter_map(|p| p.as_str().map(str::to_string))
            .collect();
        if !dropped.is_empty() && !now.is_empty() {
            out.push(format!(
                "workspace.protected no longer includes {} from preset {}",
                dropped.join(", "),
                r.preset
            ));
        }
    }
    out
}

/// Parse a Kubernetes-style binary quantity (`512Mi`, `4Gi`, or plain bytes).
pub fn parse_quantity(s: &str) -> Result<u64, Error> {
    let bad = || Error::Invalid(format!("invalid memory quantity '{s}'"));
    let (num, mult) = match s.get(s.len().saturating_sub(2)..) {
        Some("Ki") => (&s[..s.len() - 2], 1u64 << 10),
        Some("Mi") => (&s[..s.len() - 2], 1 << 20),
        Some("Gi") => (&s[..s.len() - 2], 1 << 30),
        Some("Ti") => (&s[..s.len() - 2], 1 << 40),
        _ => (s, 1),
    };
    num.parse::<u64>()
        .map_err(|_| bad())?
        .checked_mul(mult)
        .ok_or_else(bad)
}

/// Parse a duration like `30m`, `4h`, `1d`.
pub fn parse_duration(s: &str) -> Result<Duration, Error> {
    let bad = || Error::Invalid(format!("invalid duration '{s}'"));
    let unit = s.chars().last().ok_or_else(bad)?;
    let n: u64 = s[..s.len() - unit.len_utf8()].parse().map_err(|_| bad())?;
    let secs = match unit {
        's' => Some(n),
        'm' => n.checked_mul(60),
        'h' => n.checked_mul(3600),
        'd' => n.checked_mul(86400),
        _ => None,
    }
    .ok_or_else(bad)?;
    Ok(Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities_and_durations() {
        assert_eq!(parse_quantity("4Gi").unwrap(), 4 << 30);
        assert_eq!(parse_quantity("512Mi").unwrap(), 512 << 20);
        assert_eq!(parse_quantity("1000").unwrap(), 1000);
        assert!(parse_quantity("99999999999Ti").is_err());
        assert_eq!(parse_duration("4h").unwrap(), Duration::from_secs(4 * 3600));
        assert_eq!(parse_duration("30m").unwrap(), Duration::from_secs(1800));
        assert!(parse_duration("4x").is_err());
    }

    #[test]
    fn resolves_typed_model_with_warnings() {
        let text = "version: 1\nsecrets:\n  ANTHROPIC_API_KEY:\n    from: keychain://fortling/anthropic-api-key\n    hosts: [api.anthropic.com]\n";
        let (_, spec, warnings) = crate::resolve(text, None).unwrap();
        assert_eq!(spec.runtime.isolation, Isolation::Container);
        assert!(spec.secrets["ANTHROPIC_API_KEY"].inject.headers);
        assert!(!spec.secrets["ANTHROPIC_API_KEY"].inject.body);
        assert!(
            warnings.iter().any(|w| w.contains("does not permit")),
            "{warnings:?}"
        );
    }

    #[test]
    fn secret_and_env_collision_is_an_error() {
        let text = "version: 1\nagent: { env: { K: x } }\nsecrets: { K: { from: 'env://K', hosts: [] } }\n";
        assert!(crate::resolve(text, None).is_err());
    }

    #[test]
    fn warns_when_file_weakens_preset() {
        let text = "version: 1\npreset: strict\nruntime: { isolation: container }\n\
                    profiles: { p: { network: { egress: { default: allow } } } }\n";
        let (_, _, w) = crate::resolve(text, Some("p")).unwrap();
        assert!(
            w.iter()
                .any(|w| w.contains("/runtime/isolation is 'container' (file)")),
            "{w:?}"
        );
        assert!(w.iter().any(|w| w.contains("(profile:p)")), "{w:?}");
        let (_, _, w) = crate::resolve("version: 1\npreset: strict\n", None).unwrap();
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn preview_port_forms() {
        let text = "version: 1\npreview: { ports: [3000, { port: 5173, rewriteHost: false }] }\n";
        let (_, spec, _) = crate::resolve(text, None).unwrap();
        let PreviewPorts::List(ports) = &spec.preview.ports else {
            panic!()
        };
        assert_eq!(
            ports.iter().map(PreviewPort::port).collect::<Vec<_>>(),
            [3000, 5173]
        );
    }
}
