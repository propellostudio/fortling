//! Sandbox images: agentd's catalog (`base/node-24`, `base/python-3.13`,
//! `base/go-1.25`) and per-agent CLI layers.
//!
//! - Catalog Dockerfiles are embedded in agentd and built by the daemon on first
//!   use, tagged by the hash of their text. They are never pulled (D34).
//! - The agent CLI a repo uses is installed as its own layer on top, at an exact
//!   version: `agent.version` if set, else the version last installed with
//!   `agentd agents update` (the latest at first use). The install happens in an
//!   image build (with npm's integrity checks), never inside a sandbox, so the
//!   agent cannot change its own CLI and needs no registry access.
//! - What a session runs is resolved at `agentd up` and stored with the session,
//!   so a later update takes effect only on the next `up` (D46).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agentd_driver::{BuildRequest, SandboxDriver};
use agentd_spec::ResolvedSpec;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Catalog name → Dockerfile.
pub const CATALOG: [(&str, &str); 3] = [
    (
        "node-24",
        include_str!("../../../images/node-24/Dockerfile"),
    ),
    (
        "python-3.13",
        include_str!("../../../images/python-3.13/Dockerfile"),
    ),
    (
        "go-1.25",
        include_str!("../../../images/go-1.25/Dockerfile"),
    ),
];

/// A known agent CLI: `agent.name`, npm package, binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentCli {
    pub name: &'static str,
    pub package: &'static str,
    pub bin: &'static str,
}

pub const AGENTS: [AgentCli; 4] = [
    AgentCli {
        name: "claude-code",
        package: "@anthropic-ai/claude-code",
        bin: "claude",
    },
    AgentCli {
        name: "codex",
        package: "@openai/codex",
        bin: "codex",
    },
    AgentCli {
        name: "gemini-cli",
        package: "@google/gemini-cli",
        bin: "gemini",
    },
    AgentCli {
        name: "opencode",
        package: "opencode-ai",
        bin: "opencode",
    },
];

pub const LABEL_CATALOG: &str = "dev.agentd.catalog";
pub const LABEL_AGENT: &str = "dev.agentd.agent";
pub const LABEL_AGENT_VERSION: &str = "dev.agentd.agent-version";

pub fn agent_cli(name: &str) -> Option<AgentCli> {
    AGENTS.iter().copied().find(|a| a.name == name)
}

fn catalog_dockerfile(name: &str) -> Option<&'static str> {
    CATALOG.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}

fn short_hash(text: &str, bytes: usize) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(bytes)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// `2.1.4`, `1.0.0-beta.2`, `1.0.0+build.5`: exact versions only (also what
/// the schema allows). Anything else could inject into a Dockerfile.
pub fn valid_version(v: &str) -> bool {
    let (core, rest) = match v.find(['-', '+']) {
        Some(i) => (&v[..i], &v[i + 1..]),
        None => (v, ""),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        && (v.len() == core.len()
            || (!rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))))
        && v.len() <= 64
}

/// The local tag of catalog image `name`: changes whenever its Dockerfile does.
pub fn base_tag(name: &str) -> Option<String> {
    catalog_dockerfile(name).map(|d| format!("agentd-base-{name}:{}", short_hash(d, 6)))
}

pub fn base_build(name: &str) -> Option<BuildRequest> {
    let dockerfile = catalog_dockerfile(name)?;
    Some(BuildRequest {
        tag: base_tag(name)?,
        dockerfile: dockerfile.to_string(),
        labels: BTreeMap::from([(LABEL_CATALOG.into(), name.into())]),
    })
}

/// The layer installing `agent` at `version` on catalog image `base`.
pub fn agent_build(base: &str, agent: AgentCli, version: &str) -> Result<BuildRequest> {
    if !valid_version(version) {
        bail!("'{version}' is not an exact version (e.g. 2.1.4)");
    }
    let base_tag = base_tag(base).ok_or_else(|| anyhow!("'{base}' is not in the catalog"))?;
    let base_hash = base_tag.rsplit(':').next().unwrap_or_default();
    let dockerfile = format!(
        "FROM {base_tag}\n\
         RUN npm install -g --no-fund --no-audit --loglevel=error {pkg}@{version} \\\n \
         && npm cache clean --force \\\n \
         && {bin} --version\n\
         LABEL {LABEL_AGENT}=\"{name}\" {LABEL_AGENT_VERSION}=\"{version}\"\n",
        pkg = agent.package,
        bin = agent.bin,
        name = agent.name,
    );
    Ok(BuildRequest {
        tag: format!(
            "agentd-agent-{}:{}-{base}-{base_hash}",
            agent.name,
            version.replace('+', "_")
        ),
        dockerfile,
        labels: BTreeMap::from([
            (LABEL_AGENT.into(), agent.name.into()),
            (LABEL_AGENT_VERSION.into(), version.into()),
        ]),
    })
}

/// The image a session runs, as resolved at `agentd up`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub image: String,
    /// Built here (catalog or agent layer): never pulled.
    pub local: bool,
    /// What it was resolved from ([`key`]): a spec with another key needs a new
    /// resolution (and a recreate).
    pub key: String,
    /// The agent CLI version installed in it, if agentd installed one.
    #[serde(default)]
    pub agent_version: Option<String>,
}

/// The parts of a spec that decide its image.
pub fn key(spec: &ResolvedSpec) -> String {
    format!(
        "{}|{}|{}",
        spec.runtime.image,
        spec.agent.name,
        spec.agent.version.as_deref().unwrap_or("")
    )
}

/// Installed agent versions: what unpinned repos use (`agents.json` in the
/// daemon's state dir).
pub struct Versions {
    path: PathBuf,
}

impl Versions {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("agents.json"),
        }
    }

    pub fn load(&self) -> BTreeMap<String, String> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn current(&self, agent: &str) -> Option<String> {
        self.load().remove(agent)
    }

    pub fn set(&self, agent: &str, version: &str) -> Result<()> {
        let mut all = self.load();
        all.insert(agent.into(), version.into());
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&all)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("writing {}", self.path.display()))
    }
}

/// The newest published version of `agent`, asked of npm from a throwaway
/// container of catalog image `base` (built if needed).
pub async fn latest(driver: &dyn SandboxDriver, base: &str, agent: AgentCli) -> Result<String> {
    let req = base_build(base).ok_or_else(|| anyhow!("'{base}' is not in the catalog"))?;
    driver.build_image(&req).await?;
    let out = driver
        .run_tool(
            &req.tag,
            vec![
                "npm".into(),
                "view".into(),
                agent.package.into(),
                "version".into(),
            ],
        )
        .await
        .with_context(|| format!("asking npm for the latest {}", agent.package))?;
    let v = out.trim().to_string();
    if !valid_version(&v) {
        bail!(
            "npm returned an unexpected version for {}: {v:?}",
            agent.package
        );
    }
    Ok(v)
}

/// Make sure the image for `spec` exists (building the catalog image and agent
/// layer as needed) and say which it is. `actions` gets what was built.
pub async fn resolve(
    driver: &dyn SandboxDriver,
    spec: &ResolvedSpec,
    versions: &Versions,
    actions: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<Resolved> {
    let key = key(spec);
    let name = &spec.runtime.image;
    let Some(base) = name.strip_prefix("base/").filter(|b| base_tag(b).is_some()) else {
        if name.starts_with("base/") {
            warnings.push(format!(
                "'{name}' is not in the image catalog (base/node-24, base/python-3.13, base/go-1.25)"
            ));
        }
        if agent_cli(&spec.agent.name).is_some() {
            warnings.push(format!(
                "runtime.image '{name}' is not from the catalog: agentd does not install the {} CLI in it",
                spec.agent.name
            ));
        }
        return Ok(Resolved {
            image: name.clone(),
            local: false,
            key,
            agent_version: None,
        });
    };
    let base_req = base_build(base).expect("catalog image");
    if driver.build_image(&base_req).await? {
        actions.push(format!("built image base/{base}"));
    }
    let Some(agent) = agent_cli(&spec.agent.name) else {
        return Ok(Resolved {
            image: base_req.tag,
            local: true,
            key,
            agent_version: None,
        });
    };
    let version = match &spec.agent.version {
        Some(v) => v.clone(),
        None => match versions.current(agent.name) {
            Some(v) => v,
            None => {
                let v = latest(driver, base, agent).await?;
                versions.set(agent.name, &v)?;
                v
            }
        },
    };
    let req = agent_build(base, agent, &version)?;
    if driver
        .build_image(&req)
        .await
        .with_context(|| format!("installing {} {version}", agent.package))?
    {
        actions.push(format!("installed {} {version} on base/{base}", agent.name));
    }
    Ok(Resolved {
        image: req.tag,
        local: true,
        key,
        agent_version: Some(version),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_exact() {
        for ok in [
            "2.1.4",
            "0.0.1",
            "1.0.0-beta.2",
            "1.0.0+build.5",
            "10.20.30-rc.1+x",
        ] {
            assert!(valid_version(ok), "{ok}");
        }
        for bad in [
            "",
            "latest",
            "2.1",
            "2.1.x",
            "^2.1.4",
            "~2.1.4",
            "2.1.4 ",
            "2.1.4\nRUN rm -rf /",
            "2.1.4 && curl evil",
            "v2.1.4",
            "1.0.0-",
            "1.0.0-a b",
            "2.1.4;",
            "1..2",
        ] {
            assert!(!valid_version(bad), "{bad:?}");
        }
    }

    #[test]
    fn tags_follow_the_dockerfiles() {
        let t = base_tag("node-24").unwrap();
        assert!(t.starts_with("agentd-base-node-24:"), "{t}");
        assert_eq!(t.len(), "agentd-base-node-24:".len() + 12);
        assert!(base_tag("node-18").is_none());
        for (name, d) in CATALOG {
            assert!(
                d.contains(&format!("dev.agentd.catalog=\"{name}\"")),
                "{name}"
            );
            assert!(!d.contains("--mount"), "{name}: classic builder only");
            assert!(d.contains("DISABLE_AUTOUPDATER=1"), "{name}");
        }
    }

    #[test]
    fn agent_layer() {
        let claude = agent_cli("claude-code").unwrap();
        let r = agent_build("node-24", claude, "2.1.4").unwrap();
        assert!(
            r.tag.starts_with("agentd-agent-claude-code:2.1.4-node-24-"),
            "{}",
            r.tag
        );
        assert!(
            r.dockerfile
                .starts_with(&format!("FROM {}\n", base_tag("node-24").unwrap()))
        );
        assert!(r.dockerfile.contains(
            "npm install -g --no-fund --no-audit --loglevel=error @anthropic-ai/claude-code@2.1.4"
        ));
        assert!(r.dockerfile.contains("&& claude --version"));
        assert_eq!(r.labels[LABEL_AGENT_VERSION], "2.1.4");
        let b = agent_build("node-24", claude, "1.0.0+b.1").unwrap();
        assert!(b.tag.contains("1.0.0_b.1"), "{}", b.tag);
        assert!(agent_build("node-24", claude, "latest").is_err());
        assert!(agent_build("node-18", claude, "2.1.4").is_err());
        assert!(agent_cli("custom").is_none());
    }

    #[test]
    fn versions_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let v = Versions::new(dir.path());
        assert_eq!(v.current("codex"), None);
        v.set("codex", "0.5.0").unwrap();
        v.set("claude-code", "2.1.4").unwrap();
        v.set("codex", "0.6.0").unwrap();
        assert_eq!(v.current("codex").as_deref(), Some("0.6.0"));
        assert_eq!(v.load().len(), 2);
    }
}
