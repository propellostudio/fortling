//! Sandbox images: fortling's catalog (`base/node-24`, `base/python-3.13`,
//! `base/go-1.25`) and per-agent CLI layers.
//!
//! - Catalog Dockerfiles are embedded in fortling and built by the daemon on first
//!   use, tagged by the hash of their text. They are never pulled (D34).
//! - On any other image that lacks the agent's CLI, fortling adds it too, with
//!   its own Node under `/opt/fortling` (D78).
//! - Which npm package and binary an agent uses comes from the agent catalog
//!   (`fortling_catalog`, M5.6); the layer's tag hashes its Dockerfile (D53).
//! - The agent CLI a repo uses is installed as its own layer on top, at an exact
//!   version: `agent.version` if set, else the version last installed with
//!   `fortling agents update` (the latest at first use). The install happens in an
//!   image build (with npm's integrity checks), never inside a sandbox, so the
//!   agent cannot change its own CLI and needs no registry access.
//! - Agent layers also install `activity::BASH_HOOK` as `BASH_ENV`, which
//!   notes the commands agents run for the session log (M6).
//! - What a session runs is resolved at `fortling up` and stored with the session,
//!   so a later update takes effect only on the next `up` (D46).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use fortling_driver::{BuildRequest, SandboxDriver};
use fortling_spec::ResolvedSpec;
use fortling_spec::catalog::{Agent, Catalog};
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

/// Where agent layers install the session log's command hook (M6), which
/// every non-interactive bash reads through `BASH_ENV`.
pub const HOOK_PATH: &str = "/etc/fortling/bash-env.sh";

pub const LABEL_CATALOG: &str = "dev.fortling.catalog";
pub const LABEL_AGENT: &str = "dev.fortling.agent";
pub const LABEL_AGENT_VERSION: &str = "dev.fortling.agent-version";
pub const LABEL_IMAGE_ID: &str = "dev.fortling.image-id";

/// The Node an agent CLI added to another image runs on, by its C library.
const NODE_GLIBC: &str = "docker.io/library/node:24-bookworm-slim";
const NODE_MUSL: &str = "docker.io/library/node:24-alpine";

/// Name the probe runs under (`$0` of the shell script).
const PROBE_NAME: &str = "fortling-image-probe";
/// What an image has; `$1`: the agent's binary.
const PROBE: &str = r#"command -v "$1" >/dev/null 2>&1 && echo cli
[ -e /etc/alpine-release ] && echo alpine
command -v git >/dev/null 2>&1 && echo git
command -v dpkg >/dev/null 2>&1 && command -v curl >/dev/null 2>&1 && echo gh-ready
echo probed"#;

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
    catalog_dockerfile(name).map(|d| format!("fortling-base-{name}:{}", short_hash(d, 6)))
}

pub fn base_build(name: &str) -> Option<BuildRequest> {
    let dockerfile = catalog_dockerfile(name)?;
    Some(BuildRequest {
        tag: base_tag(name)?,
        dockerfile: dockerfile.to_string(),
        labels: BTreeMap::from([(LABEL_CATALOG.into(), name.into())]),
        files: vec![],
    })
}

/// The layer installing agent `name` (as the agent catalog describes it) at
/// `version` on catalog image `base`.
pub fn agent_build(base: &str, name: &str, agent: &Agent, version: &str) -> Result<BuildRequest> {
    if !valid_version(version) {
        bail!("'{version}' is not an exact version (e.g. 2.1.4)");
    }
    check_agent(name, agent)?;
    let base_tag = base_tag(base).ok_or_else(|| anyhow!("'{base}' is not in the catalog"))?;
    let agent_env = agent_env(name);
    let dockerfile = format!(
        "FROM {base_tag}\n\
         RUN npm install -g --no-fund --no-audit --loglevel=error {pkg}@{version} \\\n \
         && npm cache clean --force \\\n \
         && {bin} --version\n\
         RUN mkdir -p /etc/fortling \\\n \
         && echo {hook} | base64 -d > {HOOK_PATH} \\\n \
         && chmod 0644 {HOOK_PATH}\n\
         ENV BASH_ENV={HOOK_PATH}\n\
         {agent_env}\
         LABEL {LABEL_AGENT}=\"{name}\" {LABEL_AGENT_VERSION}=\"{version}\"\n",
        pkg = agent.npm,
        bin = agent.bin,
        hook = base64::engine::general_purpose::STANDARD.encode(crate::activity::BASH_HOOK),
    );
    // Tagged by the Dockerfile's hash, which covers the base image and the
    // package: a catalog change to either is a new image.
    Ok(BuildRequest {
        tag: format!(
            "fortling-agent-{name}:{}-{base}-{}",
            version.replace('+', "_"),
            short_hash(&dockerfile, 6)
        ),
        dockerfile,
        labels: BTreeMap::from([
            (LABEL_AGENT.into(), name.into()),
            (LABEL_AGENT_VERSION.into(), version.into()),
        ]),
        files: vec![],
    })
}

// The catalog validates these too; they go into a Dockerfile.
fn check_agent(name: &str, agent: &Agent) -> Result<()> {
    if !fortling_spec::catalog::valid_name(name)
        || !fortling_spec::catalog::valid_npm(&agent.npm)
        || !fortling_spec::catalog::valid_bin(&agent.bin)
    {
        bail!("agent '{name}' has an invalid npm package or binary in the catalog");
    }
    Ok(())
}

// Claude Code turns its prompt suggestions on with a fetched feature flag,
// which CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC stops it fetching (D40).
// Set in the image, not the exec, so `agent.env` can still turn them off.
fn agent_env(name: &str) -> &'static str {
    match name {
        "claude-code" => "ENV CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=true\n",
        _ => "",
    }
}

/// An image reference that is safe to put in a Dockerfile.
fn valid_image(image: &str) -> bool {
    image.starts_with(|c: char| c.is_ascii_alphanumeric())
        && image
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/' | ':' | '@'))
}

/// What the probe found in an image outside the catalog.
#[derive(Debug, Default)]
struct Probe {
    cli: bool,
    alpine: bool,
    git: bool,
    /// Has what [`gh_build`] needs.
    gh_ready: bool,
}

async fn probe(driver: &dyn SandboxDriver, image: &str, bin: &str) -> Result<Probe> {
    let cmd = ["sh", "-c", PROBE, PROBE_NAME, bin];
    let out = driver
        .run_tool(image, cmd.map(String::from).to_vec())
        .await
        .with_context(|| format!("cannot look inside '{image}' (fortling needs sh in it)"))?;
    let has = |word: &str| out.lines().any(|l| l == word);
    if !has("probed") {
        bail!("cannot look inside '{image}': no answer from it");
    }
    Ok(Probe {
        cli: has("cli"),
        alpine: has("alpine"),
        git: has("git"),
        gh_ready: has("gh-ready"),
    })
}

/// The layer adding agent `name` at `version` to `image`, which is outside the
/// catalog. The CLI is installed beside our own Node and copied in under
/// `/opt/fortling`, so the image's own tools stay as they are.
pub fn layer_build(
    image: &str,
    image_id: &str,
    alpine: bool,
    name: &str,
    agent: &Agent,
    version: &str,
) -> Result<BuildRequest> {
    if !valid_version(version) {
        bail!("'{version}' is not an exact version (e.g. 2.1.4)");
    }
    check_agent(name, agent)?;
    if !valid_image(image) || !valid_image(image_id) {
        bail!("'{image}' is not an image reference");
    }
    let node = if alpine { NODE_MUSL } else { NODE_GLIBC };
    // Claude Code on musl needs these, and the system's ripgrep.
    let (packages, libc_env) = if alpine {
        (
            "RUN apk add --no-cache libgcc libstdc++ ripgrep\n",
            "ENV USE_BUILTIN_RIPGREP=0\n",
        )
    } else {
        ("", "")
    };
    let agent_env = agent_env(name);
    // The wrapper runs a JavaScript CLI with our Node. It goes last on PATH, so
    // the image's own Node, if any, still comes first.
    let dockerfile = format!(
        "FROM {node} AS cli\n\
         RUN npm install -g --prefix /opt/fortling --no-fund --no-audit --loglevel=error {pkg}@{version} \\\n \
         && cp /usr/local/bin/node /opt/fortling/bin/node \\\n \
         && mkdir -p /opt/fortling/wrap \\\n \
         && run=\"$(readlink -f /opt/fortling/bin/{bin})\" \\\n \
         && if head -n 1 \"$run\" | grep -aq '^#!.*node'; then run=\"/opt/fortling/bin/node $run\"; fi \\\n \
         && printf '#!/bin/sh\\nexport PATH=\"$PATH:/opt/fortling/bin\"\\nexec %s \"$@\"\\n' \"$run\" > /opt/fortling/wrap/{bin} \\\n \
         && chmod 0755 /opt/fortling/wrap/{bin}\n\
         FROM {image}\n\
         USER root\n\
         {packages}\
         COPY --from=cli /opt/fortling /opt/fortling\n\
         RUN mkdir -p /usr/local/bin /etc/fortling \\\n \
         && ln -sf /opt/fortling/wrap/{bin} /usr/local/bin/{bin} \\\n \
         && echo {hook} | base64 -d > {HOOK_PATH} \\\n \
         && chmod 0644 {HOOK_PATH} \\\n \
         && {bin} --version\n\
         ENV BASH_ENV={HOOK_PATH}\n\
         ENV DISABLE_AUTOUPDATER=1 NO_UPDATE_NOTIFIER=1\n\
         {libc_env}\
         {agent_env}\
         LABEL {LABEL_AGENT}=\"{name}\" {LABEL_AGENT_VERSION}=\"{version}\" {LABEL_IMAGE_ID}=\"{image_id}\"\n",
        pkg = agent.npm,
        bin = agent.bin,
        hook = base64::engine::general_purpose::STANDARD.encode(crate::activity::BASH_HOOK),
    );
    // The image's ID is in the Dockerfile, so a changed image is a new tag.
    Ok(BuildRequest {
        tag: format!(
            "fortling-custom-{name}:{}-{}",
            version.replace('+', "_"),
            short_hash(&dockerfile, 6)
        ),
        dockerfile,
        labels: BTreeMap::from([
            (LABEL_AGENT.into(), name.into()),
            (LABEL_AGENT_VERSION.into(), version.into()),
        ]),
        files: vec![],
    })
}

/// The image a session runs, as resolved at `fortling up`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resolved {
    pub image: String,
    /// Built here (catalog or agent layer): never pulled.
    pub local: bool,
    /// What it was resolved from ([`key`]): a spec with another key needs a new
    /// resolution (and a recreate).
    pub key: String,
    /// The agent CLI version installed in it, if fortling installed one.
    #[serde(default)]
    pub agent_version: Option<String>,
}

/// The `gh` release installed for projects that name a GitHub repository, with
/// the SHA-256 of its archives from the release's checksums file. Update all
/// three together.
const GH_VERSION: &str = "2.108.0";
const GH_SHA256_AMD64: &str = "09e70fd99387e52be0194131aafbac111d3404970ccc0a936f77654bba5f691e";
const GH_SHA256_ARM64: &str = "46bb1b078dc84ce817b6a14dc1eeb3e1d7c7e6c16f61a84b73ed8a2f4466df02";

/// The layer adding `gh` on top of the local image `from`.
pub fn gh_build(from: &str) -> BuildRequest {
    let dockerfile = format!(
        "FROM {from}\n\
         RUN set -eu; arch=\"$(dpkg --print-architecture)\"; \\\n \
         case \"$arch\" in amd64) sum={GH_SHA256_AMD64} ;; arm64) sum={GH_SHA256_ARM64} ;; \\\n \
         *) echo \"gh: unsupported architecture $arch\" >&2; exit 1 ;; esac; \\\n \
         dir=\"gh_{GH_VERSION}_linux_$arch\"; \\\n \
         curl -fsSL -o /tmp/gh.tar.gz \"https://github.com/cli/cli/releases/download/v{GH_VERSION}/$dir.tar.gz\"; \\\n \
         echo \"$sum  /tmp/gh.tar.gz\" | sha256sum -c -; \\\n \
         tar -xzf /tmp/gh.tar.gz -C /tmp; \\\n \
         install -m 0755 \"/tmp/$dir/bin/gh\" /usr/local/bin/gh; \\\n \
         rm -rf /tmp/gh.tar.gz \"/tmp/$dir\"; \\\n \
         gh --version\n"
    );
    BuildRequest {
        tag: format!("fortling-gh:{GH_VERSION}-{}", short_hash(&dockerfile, 6)),
        dockerfile,
        labels: BTreeMap::new(),
        files: vec![],
    }
}

/// The parts of a spec (and the catalog) that decide its image.
pub fn key(spec: &ResolvedSpec, catalog: &Catalog) -> String {
    let cli = catalog
        .agent(&spec.agent.name)
        .map(|a| format!("{}|{}", a.npm, a.bin))
        .unwrap_or_default();
    let gh = match spec.github.is_unset() {
        true => "",
        false => "|gh",
    };
    format!(
        "{}|{}|{}|{cli}{gh}",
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
pub async fn latest(driver: &dyn SandboxDriver, base: &str, agent: &Agent) -> Result<String> {
    if !fortling_spec::catalog::valid_npm(&agent.npm) {
        bail!("'{}' is not an npm package name", agent.npm);
    }
    let req = base_build(base).ok_or_else(|| anyhow!("'{base}' is not in the catalog"))?;
    driver.build_image(&req).await?;
    let out = driver
        .run_tool(
            &req.tag,
            vec![
                "npm".into(),
                "view".into(),
                agent.npm.clone(),
                "version".into(),
            ],
        )
        .await
        .with_context(|| format!("asking npm for the latest {}", agent.npm))?;
    let v = out.trim().to_string();
    if !valid_version(&v) {
        bail!(
            "npm returned an unexpected version for {}: {v:?}",
            agent.npm
        );
    }
    Ok(v)
}

/// Make sure the image for `spec` exists (building the catalog image, agent
/// layer and `gh` layer as needed) and say which it is. `actions` gets what was
/// built.
pub async fn resolve(
    driver: &dyn SandboxDriver,
    spec: &ResolvedSpec,
    catalog: &Catalog,
    versions: &Versions,
    actions: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<Resolved> {
    let (mut image, takes_gh) =
        resolve_agent(driver, spec, catalog, versions, actions, warnings).await?;
    if spec.github.is_unset() {
        return Ok(image);
    }
    if !takes_gh {
        warnings.push(format!(
            "fortling cannot install gh in runtime.image '{}', \
             and git there needs gh to use your GitHub token",
            spec.runtime.image
        ));
        return Ok(image);
    }
    let req = gh_build(&image.image);
    if driver
        .build_image(&req)
        .await
        .with_context(|| format!("installing gh {GH_VERSION}"))?
    {
        actions.push(format!("installed gh {GH_VERSION}"));
    }
    image.image = req.tag;
    Ok(image)
}

/// The image with the agent in it, and whether [`gh_build`] works on it.
async fn resolve_agent(
    driver: &dyn SandboxDriver,
    spec: &ResolvedSpec,
    catalog: &Catalog,
    versions: &Versions,
    actions: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<(Resolved, bool)> {
    let key = key(spec, catalog);
    let image = &spec.runtime.image;
    let Some(base) = image
        .strip_prefix("base/")
        .filter(|b| base_tag(b).is_some())
    else {
        return resolve_other(driver, spec, catalog, versions, key, actions, warnings).await;
    };
    let base_req = base_build(base).expect("catalog image");
    if driver.build_image(&base_req).await? {
        actions.push(format!("built image base/{base}"));
    }
    let name = spec.agent.name.as_str();
    let Some(agent) = catalog.agent(name) else {
        let resolved = Resolved {
            image: base_req.tag,
            local: true,
            key,
            agent_version: None,
        };
        return Ok((resolved, true));
    };
    let version = version(driver, spec, agent, versions, base).await?;
    let req = agent_build(base, name, agent, &version)?;
    if driver
        .build_image(&req)
        .await
        .with_context(|| format!("installing {} {version}", agent.npm))?
    {
        actions.push(format!("installed {name} {version} on base/{base}"));
    }
    let resolved = Resolved {
        image: req.tag,
        local: true,
        key,
        agent_version: Some(version),
    };
    Ok((resolved, true))
}

/// An image outside the catalog: used as it is if it has the agent's CLI (or the
/// agent is not in the catalog), and with the CLI added otherwise.
async fn resolve_other(
    driver: &dyn SandboxDriver,
    spec: &ResolvedSpec,
    catalog: &Catalog,
    versions: &Versions,
    key: String,
    actions: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<(Resolved, bool)> {
    let image = &spec.runtime.image;
    // Never pulled: "base/..." on a registry is not ours.
    if image.starts_with("base/") {
        bail!(
            "'{image}' is not in the image catalog (base/node-24, base/python-3.13, base/go-1.25)"
        );
    }
    let as_it_is = Resolved {
        image: image.clone(),
        local: false,
        key: key.clone(),
        agent_version: None,
    };
    let name = spec.agent.name.as_str();
    let Some(agent) = catalog.agent(name) else {
        return Ok((as_it_is, false));
    };
    check_agent(name, agent)?;
    if !valid_image(image) {
        bail!("'{image}' is not an image reference");
    }
    let id = driver.image_id(image).await?;
    let found = probe(driver, image, &agent.bin).await?;
    if !found.git {
        warnings.push(format!(
            "'{image}' has no git: the agent cannot commit in it"
        ));
    }
    if found.cli {
        return Ok((as_it_is, false));
    }
    // npm is asked for the latest version from a catalog image.
    let version = version(driver, spec, agent, versions, "node-24").await?;
    let req = layer_build(image, &id, found.alpine, name, agent, &version)?;
    if driver.build_image(&req).await.with_context(|| {
        format!(
            "could not add {name} {version} to '{image}'. Choose a recommended image \
             (base/node-24, base/python-3.13, base/go-1.25), or one that already contains it"
        )
    })? {
        actions.push(format!("installed {name} {version} on {image}"));
    }
    let resolved = Resolved {
        image: req.tag,
        local: true,
        key,
        agent_version: Some(version),
    };
    Ok((resolved, found.gh_ready))
}

/// The agent version to install: pinned, else the one last installed, else the
/// latest, which is then recorded.
async fn version(
    driver: &dyn SandboxDriver,
    spec: &ResolvedSpec,
    agent: &Agent,
    versions: &Versions,
    base: &str,
) -> Result<String> {
    let name = spec.agent.name.as_str();
    if let Some(v) = &spec.agent.version {
        return Ok(v.clone());
    }
    if let Some(v) = versions.current(name) {
        return Ok(v);
    }
    let v = latest(driver, base, agent).await?;
    versions.set(name, &v)?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gh_is_pinned_and_checked() {
        let r = gh_build("fortling-base-node-24:abc");
        assert!(r.dockerfile.starts_with("FROM fortling-base-node-24:abc\n"));
        for want in [
            GH_VERSION,
            GH_SHA256_AMD64,
            GH_SHA256_ARM64,
            "sha256sum -c -",
        ] {
            assert!(r.dockerfile.contains(want), "{want}: {}", r.dockerfile);
        }
        for sum in [GH_SHA256_AMD64, GH_SHA256_ARM64] {
            assert_eq!(sum.len(), 64);
        }
        assert_ne!(r.tag, gh_build("fortling-base-go-1.25:abc").tag);
    }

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
        assert!(t.starts_with("fortling-base-node-24:"), "{t}");
        assert_eq!(t.len(), "fortling-base-node-24:".len() + 12);
        assert!(base_tag("node-18").is_none());
        for (name, d) in CATALOG {
            assert!(
                d.contains(&format!("dev.fortling.catalog=\"{name}\"")),
                "{name}"
            );
            assert!(!d.contains("--mount"), "{name}: classic builder only");
            assert!(d.contains("DISABLE_AUTOUPDATER=1"), "{name}");
        }
    }

    #[test]
    fn agent_layer() {
        let catalog = fortling_spec::catalog::builtin();
        let claude = catalog.agent("claude-code").unwrap();
        let r = agent_build("node-24", "claude-code", claude, "2.1.4").unwrap();
        assert!(
            r.tag
                .starts_with("fortling-agent-claude-code:2.1.4-node-24-"),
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
        assert!(
            r.dockerfile
                .contains("ENV BASH_ENV=/etc/fortling/bash-env.sh\n")
        );
        assert!(!r.dockerfile.contains("--mount"), "classic builder only");
        let suggestions = "ENV CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=true\n";
        assert!(r.dockerfile.contains(suggestions));
        let codex = catalog.agent("codex").unwrap();
        let other = agent_build("node-24", "codex", codex, "2.1.4").unwrap();
        assert!(!other.dockerfile.contains(suggestions));
        assert_eq!(r.labels[LABEL_AGENT_VERSION], "2.1.4");
        let b = agent_build("node-24", "claude-code", claude, "1.0.0+b.1").unwrap();
        assert!(b.tag.contains("1.0.0_b.1"), "{}", b.tag);
        assert!(agent_build("node-24", "claude-code", claude, "latest").is_err());
        assert!(agent_build("node-18", "claude-code", claude, "2.1.4").is_err());
        assert!(catalog.agent("custom").is_none());
        // Another package for the same agent and version is another image.
        let mut moved = claude.clone();
        moved.npm = "@anthropic-ai/claude-code-next".into();
        let m = agent_build("node-24", "claude-code", &moved, "2.1.4").unwrap();
        assert_ne!(m.tag, r.tag);
        // Even if a catalog entry slipped past validation, nothing reaches the Dockerfile.
        let mut evil = claude.clone();
        evil.bin = "claude; curl evil".into();
        assert!(agent_build("node-24", "claude-code", &evil, "2.1.4").is_err());
    }

    #[test]
    fn layer_on_another_image() {
        let catalog = fortling_spec::catalog::builtin();
        let claude = catalog.agent("claude-code").unwrap();
        let build = |image: &str, id: &str, alpine| {
            layer_build(image, id, alpine, "claude-code", claude, "2.1.4")
        };
        let r = build("rust:latest", "sha256:aa", false).unwrap();
        assert!(
            r.tag.starts_with("fortling-custom-claude-code:2.1.4-"),
            "{}",
            r.tag
        );
        assert!(
            r.dockerfile
                .starts_with(&format!("FROM {NODE_GLIBC} AS cli\n"))
        );
        for want in [
            "\nFROM rust:latest\nUSER root\nCOPY --from=cli /opt/fortling /opt/fortling\n",
            "&& claude --version\n",
            "ENV BASH_ENV=/etc/fortling/bash-env.sh\n",
            "ENV CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=true\n",
        ] {
            assert!(r.dockerfile.contains(want), "{want:?}: {}", r.dockerfile);
        }
        assert!(!r.dockerfile.contains("apk add"));
        // A changed image is a new tag.
        assert_ne!(r.tag, build("rust:latest", "sha256:bb", false).unwrap().tag);
        let musl = build("alpine", "sha256:aa", true).unwrap();
        assert!(
            musl.dockerfile
                .starts_with(&format!("FROM {NODE_MUSL} AS cli\n"))
        );
        assert!(
            musl.dockerfile
                .contains("apk add --no-cache libgcc libstdc++ ripgrep")
        );
        // Nothing from agent.yaml can add to the Dockerfile.
        for evil in ["", "-x", "rust\nRUN id", "rust AS cli", "rust:$TAG"] {
            assert!(build(evil, "sha256:aa", false).is_err(), "{evil:?}");
        }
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
