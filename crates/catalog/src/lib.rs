//! The agent catalog (M5.6): what fortling knows about each agent CLI, as data.
//!
//! One entry per agent holds everything that used to be compiled in three
//! places: what `fortling init` writes (`command`, `env`), how the CLI layer is
//! installed (`npm`, `bin`), and how the agent signs in (`credentials`, each
//! with the only `hosts` its value is ever sent to) plus the hosts it needs to
//! start without the credential (`egress`).
//!
//! Where the effective catalog comes from ([`Store::load`]):
//! 1. the built-in catalog compiled into fortling (`catalog/agents.json`);
//! 2. replaced by an installed update if that update is signed by a trusted key
//!    and has a higher `serial` ([`Store::install`] refuses anything else, and
//!    a file that no longer verifies on load is ignored with a warning);
//! 3. then the user's `local.json`, whose entries replace or add whole agents.
//!
//! The catalog does not decide on its own where a user's credential goes:
//! hosts not in the built-in catalog need the user's approval first (see
//! `fortling_spec::auth`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

/// The catalog shipped with this fortling.
pub const BUILTIN_JSON: &str = include_str!("../../../catalog/agents.json");

/// The catalog format this fortling understands.
pub const FORMAT: u32 = 1;

/// Ed25519 public keys (base64, 32 bytes) whose signatures make a catalog
/// update acceptable. The maintainers create the key pair themselves, keep the
/// private key offline, and add only the public key here (docs/CATALOG.md).
/// Empty: this build accepts no catalog updates, only the built-in catalog
/// and the local file.
pub const TRUSTED_KEYS: &[&str] = &[];

/// Largest catalog file accepted.
pub const MAX_BYTES: usize = 1 << 20;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(pub String);

fn err<T>(msg: impl Into<String>) -> Result<T, Error> {
    Err(Error(msg.into()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    /// Format version; fortling refuses formats it does not know.
    pub format: u32,
    /// Increases with every published catalog; an update must be newer.
    pub serial: u64,
    /// `agent.name` → entry.
    pub agents: BTreeMap<String, Agent>,
}

/// One agent CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    /// Shown in the app, e.g. "Claude Code".
    pub label: String,
    /// What `fortling init` writes as `agent.command`.
    pub command: Vec<String>,
    /// Plain env vars `fortling init` writes (e.g. to stop telemetry).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// npm package installed as the agent's CLI layer.
    pub npm: String,
    /// The binary that package installs (checked with `--version`).
    pub bin: String,
    /// Hosts the agent needs to start, without any credential.
    #[serde(default)]
    pub egress: Vec<String>,
    /// Ways to sign in; the first is the default.
    #[serde(default)]
    pub credentials: Vec<Credential>,
}

/// One way to sign an agent in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    /// Stable id used in settings and the API, e.g. `subscription`.
    pub id: String,
    pub label: String,
    /// The variable the agent reads (holds a placeholder in the sandbox).
    pub env: String,
    /// Where the real value is stored: `keychain://fortling/<name>`.
    pub keychain: String,
    /// How to obtain it, shown next to the paste field.
    pub how: String,
    /// The only hosts the value is ever sent to.
    pub hosts: Vec<String>,
}

impl Agent {
    pub fn credential(&self, id: &str) -> Option<&Credential> {
        self.credentials.iter().find(|c| c.id == id)
    }
}

impl Catalog {
    pub fn parse(bytes: &[u8]) -> Result<Catalog, Error> {
        if bytes.len() > MAX_BYTES {
            return err(format!("catalog is larger than {MAX_BYTES} bytes"));
        }
        let c: Catalog =
            serde_json::from_slice(bytes).map_err(|e| Error(format!("catalog: {e}")))?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<(), Error> {
        if self.format != FORMAT {
            return err(format!(
                "catalog format {} is not supported by this fortling (it reads format {FORMAT}); update fortling",
                self.format
            ));
        }
        for (name, a) in &self.agents {
            a.validate(name)?;
        }
        Ok(())
    }

    pub fn agent(&self, name: &str) -> Option<&Agent> {
        self.agents.get(name)
    }

    /// Every host a stored value (`keychain` ref) may be sent to in this catalog.
    pub fn hosts_for_keychain(&self, keychain: &str) -> BTreeSet<String> {
        self.agents
            .values()
            .flat_map(|a| &a.credentials)
            .filter(|c| c.keychain == keychain)
            .flat_map(|c| c.hosts.iter().cloned())
            .collect()
    }
}

/// The catalog compiled into this fortling. Trusted without a signature.
pub fn builtin() -> &'static Catalog {
    static B: OnceLock<Catalog> = OnceLock::new();
    B.get_or_init(|| Catalog::parse(BUILTIN_JSON.as_bytes()).expect("built-in catalog is valid"))
}

// ---- validation -----------------------------------------------------------

fn plain_text(what: &str, s: &str, max: usize) -> Result<(), Error> {
    if s.is_empty() || s.chars().count() > max || s.chars().any(char::is_control) {
        return err(format!(
            "{what}: must be 1 to {max} characters with no control characters"
        ));
    }
    Ok(())
}

/// `agent.name` and credential ids: the schema's `name` pattern.
pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b[0] != b'-'
        && b[b.len() - 1] != b'-'
}

/// An exact hostname (no wildcard, no port), lower case, with a dot.
pub fn valid_host(s: &str) -> bool {
    s.len() <= 253
        && s.contains('.')
        && s.split('.').all(|l| {
            let b = l.as_bytes();
            !b.is_empty()
                && b.len() <= 63
                && b.iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

fn valid_env_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

/// npm package names, scoped or not. Strict: the name goes into a Dockerfile.
pub fn valid_npm(s: &str) -> bool {
    let part = |p: &str| {
        let b = p.as_bytes();
        !b.is_empty()
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b.iter().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.' | b'_')
            })
    };
    s.len() <= 214
        && match s.strip_prefix('@') {
            Some(rest) => {
                matches!(rest.split_once('/'), Some((scope, name)) if part(scope) && part(name))
            }
            None => part(s),
        }
}

/// Binary names. Strict: the name goes into a Dockerfile.
pub fn valid_bin(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.' | b'_')
        })
}

fn hosts(what: &str, list: &[String], required: bool) -> Result<(), Error> {
    if required && list.is_empty() {
        return err(format!("{what}: needs at least one host"));
    }
    if list.len() > 32 {
        return err(format!("{what}: at most 32 hosts"));
    }
    let mut seen = BTreeSet::new();
    for h in list {
        if !valid_host(h) {
            return err(format!(
                "{what}: '{h}' is not an exact host name (lower case, no wildcard or port)"
            ));
        }
        if !seen.insert(h) {
            return err(format!("{what}: '{h}' is listed twice"));
        }
    }
    Ok(())
}

impl Agent {
    pub fn validate(&self, name: &str) -> Result<(), Error> {
        if !valid_name(name) || name == "custom" {
            return err(format!(
                "agent '{name}': names are lower-case letters, digits and '-' ('custom' is reserved)"
            ));
        }
        let at = |f: &str| format!("agent '{name}': {f}");
        plain_text(&at("label"), &self.label, 64)?;
        if self.command.is_empty() || self.command.len() > 32 {
            return err(at("command: 1 to 32 arguments"));
        }
        for c in &self.command {
            plain_text(&at("command"), c, 256)?;
        }
        for (k, v) in &self.env {
            if !valid_env_name(k) {
                return err(at(&format!("env: '{k}' is not a variable name")));
            }
            if v.len() > 256 || v.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
                return err(at(&format!(
                    "env {k}: at most 256 characters, no quotes, backslashes or control characters"
                )));
            }
        }
        if !valid_npm(&self.npm) {
            return err(at(&format!(
                "npm: '{}' is not an npm package name",
                self.npm
            )));
        }
        if !valid_bin(&self.bin) {
            return err(at(&format!("bin: '{}' is not a binary name", self.bin)));
        }
        hosts(&at("egress"), &self.egress, false)?;
        let mut ids = BTreeSet::new();
        for c in &self.credentials {
            let at = |f: &str| format!("agent '{name}', credential '{}': {f}", c.id);
            if !valid_name(&c.id) || !ids.insert(&c.id) {
                return err(at("id must be a unique name"));
            }
            plain_text(&at("label"), &c.label, 64)?;
            plain_text(&at("how"), &c.how, 300)?;
            if !valid_env_name(&c.env) {
                return err(at("env is not a variable name"));
            }
            let item = c
                .keychain
                .strip_prefix("keychain://fortling/")
                .unwrap_or("");
            if !valid_bin(item) {
                return err(at("keychain must be keychain://fortling/<name>"));
            }
            hosts(&at("hosts"), &c.hosts, true)?;
        }
        Ok(())
    }
}

// ---- signatures -----------------------------------------------------------

fn decode_key(b64: &str) -> Option<[u8; 32]> {
    B64.decode(b64.trim()).ok()?.try_into().ok()
}

/// The built-in trusted keys.
pub fn trusted_keys() -> Vec<[u8; 32]> {
    TRUSTED_KEYS.iter().filter_map(|k| decode_key(k)).collect()
}

/// Check `signature` (base64 Ed25519 over exactly `bytes`) against `keys`.
pub fn verify(bytes: &[u8], signature: &str, keys: &[[u8; 32]]) -> Result<(), Error> {
    let sig = B64
        .decode(signature.trim())
        .map_err(|_| Error("signature is not base64".into()))?;
    if keys.is_empty() {
        return err(
            "this fortling trusts no catalog signing key yet, so it accepts no catalog updates (docs/CATALOG.md)",
        );
    }
    let ok = keys.iter().any(|k| {
        ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, k)
            .verify(bytes, &sig)
            .is_ok()
    });
    if ok {
        Ok(())
    } else {
        err(
            "the catalog's signature does not match any trusted key (tampered, or signed by someone else)",
        )
    }
}

/// A new signing key: (PKCS#8 document to keep secret, base64 public key).
pub fn keygen() -> Result<(Vec<u8>, String), Error> {
    use ring::signature::KeyPair;
    let rng = ring::rand::SystemRandom::new();
    let doc = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng)
        .map_err(|_| Error("key generation failed".into()))?;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(doc.as_ref())
        .map_err(|_| Error("key generation failed".into()))?;
    Ok((
        doc.as_ref().to_vec(),
        B64.encode(pair.public_key().as_ref()),
    ))
}

/// Sign `bytes` with a PKCS#8 Ed25519 key; returns the base64 signature.
pub fn sign(pkcs8: &[u8], bytes: &[u8]) -> Result<String, Error> {
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8)
        .map_err(|_| Error("not an Ed25519 PKCS#8 key".into()))?;
    Ok(B64.encode(pair.sign(bytes).as_ref()))
}

/// The public key of a PKCS#8 Ed25519 key, base64.
pub fn public_key(pkcs8: &[u8]) -> Result<String, Error> {
    use ring::signature::KeyPair;
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8)
        .map_err(|_| Error("not an Ed25519 PKCS#8 key".into()))?;
    Ok(B64.encode(pair.public_key().as_ref()))
}

// ---- the store in fortling's state directory ----------------------------------

/// An installed update as stored: the exact signed bytes and their signature,
/// in one file so they are replaced together.
#[derive(Serialize, Deserialize)]
struct Stored {
    signature: String,
    catalog: String,
}

/// The local file: whole agent entries that replace or add to the catalog.
#[derive(Deserialize)]
struct Local {
    #[serde(default)]
    agents: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    BuiltIn,
    Update,
}

/// The effective catalog and where it came from.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub catalog: Catalog,
    pub source: Source,
    /// Agents replaced or added by `local.json`.
    pub local: Vec<String>,
    /// Files that were ignored, and why.
    pub warnings: Vec<String>,
}

/// What [`Store::install`] did.
#[derive(Debug, Clone)]
pub struct Installed {
    pub serial: u64,
    /// False if exactly this catalog was already installed.
    pub changed: bool,
    /// What differs from the catalog it replaced, for people.
    pub changes: Vec<String>,
}

pub struct Store {
    dir: PathBuf,
    keys: Vec<[u8; 32]>,
}

impl Store {
    /// The catalog files under fortling's state directory, trusting the built-in keys.
    pub fn new(state_dir: &Path) -> Self {
        Self::with_keys(state_dir, vec![])
    }

    /// As [`Store::new`], also trusting `extra` keys (tests).
    pub fn with_keys(state_dir: &Path, extra: Vec<[u8; 32]>) -> Self {
        let mut keys = trusted_keys();
        keys.extend(extra);
        Self {
            dir: state_dir.join("catalog"),
            keys,
        }
    }

    pub fn update_path(&self) -> PathBuf {
        self.dir.join("update.json")
    }

    pub fn local_path(&self) -> PathBuf {
        self.dir.join("local.json")
    }

    /// The installed update, if present, signed and newer than the built-in one.
    fn installed(&self) -> Result<Option<Catalog>, Error> {
        let bytes = match std::fs::read(self.update_path()) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return err(format!("{}: {e}", self.update_path().display())),
        };
        let s: Stored = serde_json::from_slice(&bytes)
            .map_err(|e| Error(format!("{}: {e}", self.update_path().display())))?;
        verify(s.catalog.as_bytes(), &s.signature, &self.keys)?;
        let c = Catalog::parse(s.catalog.as_bytes())?;
        Ok((c.serial > builtin().serial).then_some(c))
    }

    /// The effective catalog. Never fails: a bad file is ignored with a warning.
    pub fn load(&self) -> Loaded {
        let mut warnings = vec![];
        let (mut catalog, source) = match self.installed() {
            Ok(Some(c)) => (c, Source::Update),
            Ok(None) => (builtin().clone(), Source::BuiltIn),
            Err(e) => {
                warnings.push(format!(
                    "ignoring the installed catalog update ({}): {e}; using the built-in catalog",
                    self.update_path().display()
                ));
                (builtin().clone(), Source::BuiltIn)
            }
        };
        let mut local = vec![];
        match std::fs::read(self.local_path()) {
            Ok(b) => match serde_json::from_slice::<Local>(&b) {
                Ok(l) => {
                    for (name, v) in l.agents {
                        let entry = serde_json::from_value::<Agent>(v)
                            .map_err(|e| Error(e.to_string()))
                            .and_then(|a| a.validate(&name).map(|_| a));
                        match entry {
                            Ok(a) => {
                                catalog.agents.insert(name.clone(), a);
                                local.push(name);
                            }
                            Err(e) => warnings.push(format!(
                                "{}: ignoring agent '{name}': {e}",
                                self.local_path().display()
                            )),
                        }
                    }
                }
                Err(e) => warnings.push(format!("ignoring {}: {e}", self.local_path().display())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warnings.push(format!("ignoring {}: {e}", self.local_path().display())),
        }
        Loaded {
            catalog,
            source,
            local,
            warnings,
        }
    }

    /// Verify and install a catalog update. Refused, leaving the current one
    /// in place, unless it is signed by a trusted key, valid, and newer.
    pub fn install(&self, bytes: &[u8], signature: &str) -> Result<Installed, Error> {
        verify(bytes, signature, &self.keys)?;
        let new = Catalog::parse(bytes)?;
        let text = std::str::from_utf8(bytes)
            .map_err(|_| Error("catalog is not UTF-8".into()))?
            .to_string();
        let current = match self.installed() {
            Ok(Some(c)) => c,
            _ => builtin().clone(),
        };
        if new.serial < current.serial || (new.serial == current.serial && new != current) {
            return err(format!(
                "catalog serial {} is not newer than the one in use ({}); keeping it",
                new.serial, current.serial
            ));
        }
        if new == current {
            return Ok(Installed {
                serial: new.serial,
                changed: false,
                changes: vec![],
            });
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| Error(format!("{}: {e}", self.dir.display())))?;
        let tmp = self.update_path().with_extension("json.tmp");
        let stored = serde_json::to_vec_pretty(&Stored {
            signature: signature.trim().to_string(),
            catalog: text,
        })
        .map_err(|e| Error(e.to_string()))?;
        std::fs::write(&tmp, stored).map_err(|e| Error(format!("{}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, self.update_path())
            .map_err(|e| Error(format!("{}: {e}", self.update_path().display())))?;
        Ok(Installed {
            serial: new.serial,
            changed: true,
            changes: changes(&current, &new),
        })
    }
}

fn list_diff(field: &str, old: &[String], new: &[String], out: &mut Vec<String>) {
    for h in new.iter().filter(|h| !old.contains(h)) {
        out.push(format!("{field}: + {h}"));
    }
    for h in old.iter().filter(|h| !new.contains(h)) {
        out.push(format!("{field}: - {h}"));
    }
}

/// What differs between two catalogs, one line per change.
pub fn changes(old: &Catalog, new: &Catalog) -> Vec<String> {
    let mut out = vec![];
    for (name, a) in &new.agents {
        let Some(o) = old.agents.get(name) else {
            out.push(format!("+ agent {name} ({})", a.label));
            continue;
        };
        if o.npm != a.npm || o.bin != a.bin {
            out.push(format!(
                "{name}: CLI {} ({}) → {} ({})",
                o.npm, o.bin, a.npm, a.bin
            ));
        }
        if o.command != a.command || o.env != a.env {
            out.push(format!("{name}: command or env for new agent.yaml files"));
        }
        list_diff(&format!("{name} egress"), &o.egress, &a.egress, &mut out);
        for c in &a.credentials {
            match o.credential(&c.id) {
                None => out.push(format!(
                    "{name}: + credential {} (sent to {})",
                    c.id,
                    c.hosts.join(", ")
                )),
                Some(oc) => {
                    if oc.env != c.env || oc.keychain != c.keychain {
                        out.push(format!(
                            "{name} credential {}: {} from {} → {} from {}",
                            c.id, oc.env, oc.keychain, c.env, c.keychain
                        ));
                    }
                    list_diff(
                        &format!("{name} credential {} hosts", c.id),
                        &oc.hosts,
                        &c.hosts,
                        &mut out,
                    );
                }
            }
        }
        for c in &o.credentials {
            if a.credential(&c.id).is_none() {
                out.push(format!("{name}: - credential {}", c.id));
            }
        }
    }
    for name in old.agents.keys() {
        if !new.agents.contains_key(name) {
            out.push(format!("- agent {name}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtin_catalog_is_valid() {
        let b = builtin();
        assert_eq!(
            b.agents.keys().collect::<Vec<_>>(),
            ["claude-code", "codex", "gemini-cli", "opencode"]
        );
        assert_eq!(b.agents["claude-code"].npm, "@anthropic-ai/claude-code");
        assert_eq!(
            b.hosts_for_keychain("keychain://fortling/anthropic-api-key"),
            BTreeSet::from(["api.anthropic.com".to_string()])
        );
        assert_eq!(
            trusted_keys().len(),
            TRUSTED_KEYS.len(),
            "a trusted key does not decode"
        );
    }

    #[test]
    fn names_that_reach_a_dockerfile_are_strict() {
        for ok in ["opencode-ai", "@openai/codex", "@a.b/c_d"] {
            assert!(valid_npm(ok), "{ok}");
        }
        for bad in [
            "", "@x", "@/x", "A", "x y", "x\nRUN", "x;y", "x@1", "../x", "@x/y/z", "x&&y",
        ] {
            assert!(!valid_npm(bad), "{bad:?}");
        }
        for bad in ["", "-x", "x y", "x/y", "x;y", "X"] {
            assert!(!valid_bin(bad), "{bad:?}");
        }
        for bad in [
            "*.x.com",
            "x.com:443",
            "localhost",
            "X.com",
            "x..com",
            "-x.com",
            "",
        ] {
            assert!(!valid_host(bad), "{bad:?}");
        }
    }

    fn agent() -> Agent {
        builtin().agents["codex"].clone()
    }

    #[test]
    fn entries_are_validated() {
        type Edit = Box<dyn Fn(&mut Agent)>;
        let bad: Vec<(&str, Edit)> = vec![
            ("npm", Box::new(|a| a.npm = "x && curl evil".into())),
            ("bin", Box::new(|a| a.bin = "codex --version; rm".into())),
            ("hosts", Box::new(|a| a.credentials[0].hosts = vec![])),
            (
                "hosts",
                Box::new(|a| a.credentials[0].hosts = vec!["*.evil.com".into()]),
            ),
            (
                "keychain",
                Box::new(|a| a.credentials[0].keychain = "keychain://login/x".into()),
            ),
            (
                "keychain",
                Box::new(|a| a.credentials[0].keychain = "env://X".into()),
            ),
            ("env", Box::new(|a| a.credentials[0].env = "A-B".into())),
            (
                "env",
                Box::new(|a| {
                    a.env.insert("X".into(), "a\"\nb".into());
                }),
            ),
            ("command", Box::new(|a| a.command = vec![])),
            (
                "id",
                Box::new(|a| {
                    let c = a.credentials[0].clone();
                    a.credentials.push(c);
                }),
            ),
        ];
        for (what, f) in bad {
            let mut a = agent();
            f(&mut a);
            let e = a.validate("codex").unwrap_err().to_string();
            assert!(e.contains(what), "{what}: {e}");
        }
        assert!(agent().validate("custom").is_err());
        assert!(agent().validate("Codex").is_err());
        agent().validate("aider").unwrap();
    }

    struct Signer {
        pk8: Vec<u8>,
        public: [u8; 32],
    }

    fn signer() -> Signer {
        let (pk8, public) = keygen().unwrap();
        Signer {
            pk8,
            public: decode_key(&public).unwrap(),
        }
    }

    fn newer(serial: u64, f: impl FnOnce(&mut Catalog)) -> Vec<u8> {
        let mut c = builtin().clone();
        c.serial = serial;
        f(&mut c);
        serde_json::to_vec_pretty(&c).unwrap()
    }

    #[test]
    fn updates_must_be_signed_valid_and_newer() {
        let dir = tempfile::tempdir().unwrap();
        let s = signer();
        let store = Store::with_keys(dir.path(), vec![s.public]);
        assert_eq!(store.load().source, Source::BuiltIn);

        let v2 = newer(2, |c| {
            c.agents
                .get_mut("claude-code")
                .unwrap()
                .egress
                .push("statsig.anthropic.com".into());
        });
        // Unsigned, signed by another key, or tampered after signing: refused.
        assert!(store.install(&v2, "").is_err());
        let other = signer();
        assert!(store.install(&v2, &sign(&other.pk8, &v2).unwrap()).is_err());
        let sig = sign(&s.pk8, &v2).unwrap();
        let mut tampered = v2.clone();
        let i = tampered.len() - 3;
        tampered[i] = b' ';
        assert!(store.install(&tampered, &sig).is_err());
        assert_eq!(store.load().source, Source::BuiltIn);

        let r = store.install(&v2, &sig).unwrap();
        assert!(r.changed);
        assert_eq!(r.changes, ["claude-code egress: + statsig.anthropic.com"]);
        let l = store.load();
        assert_eq!((l.source, l.catalog.serial), (Source::Update, 2));
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
        assert!(!store.install(&v2, &sig).unwrap().changed);

        // Older or same-serial-but-different: refused, v2 stays.
        let v1 = newer(1, |_| {});
        assert!(store.install(&v1, &sign(&s.pk8, &v1).unwrap()).is_err());
        let v2b = newer(2, |c| {
            c.agents.remove("codex");
        });
        assert!(store.install(&v2b, &sign(&s.pk8, &v2b).unwrap()).is_err());
        // An invalid catalog, even signed, is refused.
        let bad = newer(3, |c| c.agents.get_mut("codex").unwrap().npm = "x y".into());
        assert!(store.install(&bad, &sign(&s.pk8, &bad).unwrap()).is_err());
        assert_eq!(store.load().catalog.serial, 2);

        // Tampering with the installed file on disk: ignored, with a warning.
        let path = store.update_path();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replace("statsig.anthropic.com", "evil.example.com"),
        )
        .unwrap();
        let l = store.load();
        assert_eq!(l.source, Source::BuiltIn);
        assert!(l.warnings[0].contains("signature"), "{:?}", l.warnings);
        // Without the test key the update is not trusted either.
        std::fs::write(&path, text).unwrap();
        assert_eq!(Store::new(dir.path()).load().source, Source::BuiltIn);
    }

    #[test]
    fn local_entries_replace_or_add_agents() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path());
        std::fs::create_dir_all(store.local_path().parent().unwrap()).unwrap();
        let mut aider = serde_json::to_value(agent()).unwrap();
        aider["npm"] = "aider-cli".into();
        let mut broken = aider.clone();
        broken["bin"] = "a b".into();
        std::fs::write(
            store.local_path(),
            serde_json::to_vec(&serde_json::json!({"agents": {"aider": aider, "broken": broken}}))
                .unwrap(),
        )
        .unwrap();
        let l = store.load();
        assert_eq!(l.local, ["aider"]);
        assert_eq!(l.catalog.agents["aider"].npm, "aider-cli");
        assert!(!l.catalog.agents.contains_key("broken"));
        assert!(l.warnings[0].contains("broken"), "{:?}", l.warnings);

        std::fs::write(store.local_path(), "{ nope").unwrap();
        let l = store.load();
        assert_eq!(&l.catalog, builtin());
        assert_eq!(l.warnings.len(), 1);
    }

    #[test]
    fn format_is_checked() {
        let mut c = builtin().clone();
        c.format = 2;
        let e = Catalog::parse(&serde_json::to_vec(&c).unwrap()).unwrap_err();
        assert!(e.to_string().contains("format 2"), "{e}");
    }
}
