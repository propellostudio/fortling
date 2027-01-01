//! The user's own files, and a note about fortling, for the agent (D80).
//!
//! At each `up` the entries in the user's settings are checked and copied into
//! the session's state folder, which is mounted read-only:
//!
//! - `files/` holds the reference files, at [`REFERENCE`];
//! - `instructions.md` holds the note and the instruction files, where the
//!   agent reads instructions ([`target`]);
//! - `docs/` holds the schema and docs of this version, at [`DOCS`].
//!
//! `files/` and `instructions.md` are rewritten in place, never replaced: they
//! are what is mounted, and the sandbox is not recreated when contents change.

use std::collections::{BTreeSet, HashSet};
use std::fs::{self, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use fortling_api::attach::{
    MAX_ENTRIES, MAX_FILE, MAX_TOTAL, looks_secret, safe_name, unique_name,
};
use fortling_api::files::{EntryReport, FileReport, FilesReport, SharedFile, SharedKind};
use fortling_driver::{SandboxDriver, SandboxSpec, run_to_completion};
use fortling_spec::ResolvedSpec;
use fortling_spec::model::{EgressDefault, Preset};

use crate::egress::SessionFiles;
use crate::sandbox::{self, CACHE, HOME, SENSITIVE, WORKSPACE};

/// Where reference files are in the sandbox.
pub const REFERENCE: &str = "/mnt/ro/user";
/// Where fortling's schema and docs are in the sandbox.
pub const DOCS: &str = "/usr/share/fortling";

pub(crate) const FILES_DIR: &str = "files";
pub(crate) const DOCS_DIR: &str = "docs";
pub(crate) const NOTE: &str = "instructions.md";
/// The user's own instructions, combined; added to the note.
const OWN: &str = "own.md";

/// Largest instruction file.
const MAX_INSTRUCTIONS: u64 = 256 << 10;

/// Instruction files inside credential folders that may be shared.
const EXCEPTIONS: [(&str, &str); 3] = [
    (".claude", "CLAUDE.md"),
    (".codex", "AGENTS.md"),
    (".gemini", "GEMINI.md"),
];

const DOC_FILES: [(&str, &str); 3] = [
    ("agent.schema.json", fortling_spec::SCHEMA_JSON),
    ("README.md", include_str!("../../../README.md")),
    (
        "ARCHITECTURE.md",
        include_str!("../../../docs/ARCHITECTURE.md"),
    ),
];

/// The session's folder for shared files.
pub fn dir(state: &Path, id: &str) -> PathBuf {
    SessionFiles::new(state, id).dir.join("user")
}

/// Whether [`write`] has filled `dir`, so it can be mounted.
pub fn ready(dir: &Path) -> bool {
    dir.join(NOTE).is_file()
}

/// Where the note is mounted for `agent` to read with its instructions. Fixed here, not in the
/// agent catalog, so that a catalog update cannot place the user's files
/// elsewhere.
pub fn target(agent: &str) -> Option<String> {
    let in_home = match agent {
        // The system-wide file, outside the home folder.
        "claude-code" => return Some("/etc/claude-code/CLAUDE.md".into()),
        "codex" => ".codex/AGENTS.md",
        // Beside GEMINI.md, which Gemini writes to; see `import_note`.
        "gemini-cli" => ".gemini/fortling.md",
        "opencode" => ".config/opencode/AGENTS.md",
        _ => return None,
    };
    Some(format!("{HOME}/{in_home}"))
}

/// Make `agent` read the note, if it takes a line in a file of its own to do
/// so. Gemini CLI saves memories to its `GEMINI.md`, so that file stays
/// writable and imports the note. Returns a warning if the line cannot be added.
pub async fn import_note(driver: &dyn SandboxDriver, id: &str, agent: &str) -> Option<String> {
    /// `$1`: the instruction file; `$2`: the line it needs.
    const ADD: &str = r#"mkdir -p "${1%/*}" && { grep -qxF "$2" "$1" 2>/dev/null || printf '\n%s\n' "$2" >> "$1"; }"#;
    if agent != "gemini-cli" {
        return None;
    }
    let file = format!("{HOME}/.gemini/GEMINI.md");
    let cmd = [
        "sh",
        "-c",
        ADD,
        "fortling-import",
        file.as_str(),
        "@./fortling.md",
    ];
    let run = run_to_completion(driver, id, &cmd);
    let error = match tokio::time::timeout(Duration::from_secs(10), run).await {
        Ok(Ok((0, _, _))) => return None,
        Ok(Ok((code, _, err))) => {
            format!("exit {code}: {}", String::from_utf8_lossy(&err).trim())
        }
        Ok(Err(e)) => e.to_string(),
        Err(_) => "timed out".into(),
    };
    Some(format!(
        "{file}: could not add the fortling note and your instructions to it: {error}"
    ))
}

/// What may be shared.
pub struct Guard {
    home: Option<PathBuf>,
    denied: Vec<PathBuf>,
    /// Where the credential folders really are, if they are links.
    credentials: Vec<(PathBuf, &'static str)>,
    excepted: Vec<PathBuf>,
}

impl Guard {
    pub fn new(home: Option<&Path>, state: &Path) -> Self {
        let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
        let home = home.map(real);
        let mut credentials = vec![];
        let mut excepted = vec![];
        if let Some(home) = &home {
            for name in SENSITIVE {
                if let Ok(p) = home.join(name).canonicalize() {
                    credentials.push((p, *name));
                }
            }
            // The folder is resolved, the file name is not: a link with this
            // name to another file in a credential folder stays refused.
            for (folder, file) in EXCEPTIONS {
                if let Ok(p) = home.join(folder).canonicalize() {
                    excepted.push(p.join(file));
                }
            }
        }
        Guard {
            home,
            denied: vec![real(state)],
            credentials,
            excepted,
        }
    }

    /// Check a canonical path.
    fn check(&self, real: &Path) -> Result<()> {
        if self.excepted.iter().any(|e| e == real) {
            return Ok(());
        }
        sandbox::check_allowed(real, self.home.as_deref(), &self.denied)?;
        for (at, name) in &self.credentials {
            if real.starts_with(at) || at.starts_with(real) {
                bail!(
                    "refusing to share {}: it is or contains ~/{name}, which holds credentials",
                    real.display()
                );
            }
        }
        Ok(())
    }
}

enum Item<'a> {
    Folder,
    File { data: &'a [u8], executable: bool },
}

/// Receives what is shared, with its path relative to the entry.
type Sink<'a> = dyn FnMut(&str, Item<'_>) -> Result<()> + 'a;

/// Limits over all entries together.
#[derive(Debug, Clone, Copy, Default)]
struct Counts {
    entries: usize,
    bytes: u64,
}

struct Walk<'a> {
    guard: &'a Guard,
    counts: &'a mut Counts,
    report: EntryReport,
    /// Folders being read, to end link loops.
    above: Vec<PathBuf>,
}

impl Walk<'_> {
    fn root(&mut self, sink: &mut Sink<'_>) -> Result<()> {
        let chosen = self.report.entry.path.clone();
        let real = chosen.canonicalize().context("cannot be read")?;
        self.guard.check(&real)?;
        let meta = fs::metadata(&real)?;
        if self.report.entry.kind == SharedKind::Instructions && !meta.is_file() {
            bail!("instructions must be a file");
        }
        self.visit("", &name_of(&chosen), &real, &meta, sink)
    }

    fn visit(
        &mut self,
        rel: &str,
        name: &str,
        real: &Path,
        meta: &fs::Metadata,
        sink: &mut Sink<'_>,
    ) -> Result<()> {
        let flagged_name = (looks_secret(name) || looks_secret(&name_of(real)))
            .then_some("its name suggests credentials");
        let instructions = self.report.entry.kind == SharedKind::Instructions;
        if meta.is_dir() {
            if let Some(why) = flagged_name {
                let key = if rel.is_empty() {
                    String::new()
                } else {
                    format!("{rel}/")
                };
                let shared = self.report.entry.include.contains(&key);
                self.row(key, 0, Some(why), shared);
                if !shared {
                    return Ok(());
                }
            }
            if self.above.iter().any(|a| a == real) {
                self.report.notes.push(format!("{rel}: link loop"));
                return Ok(());
            }
            self.count()?;
            sink(rel, Item::Folder)?;
            self.above.push(real.to_path_buf());
            self.children(rel, real, sink)?;
            self.above.pop();
            return Ok(());
        }
        let shown = if rel.is_empty() { name } else { rel };
        if !meta.is_file() {
            self.report
                .notes
                .push(format!("{shown}: not a regular file"));
            return Ok(());
        }
        self.count()?;
        let limit = if instructions {
            MAX_INSTRUCTIONS
        } else {
            MAX_FILE
        };
        let read = read_checked(real, limit);
        let (data, executable) = match read {
            Ok(r) => r,
            Err(e) if rel.is_empty() => return Err(e),
            Err(e) => {
                self.report.notes.push(format!("{shown}: {e:#}"));
                return Ok(());
            }
        };
        if instructions && std::str::from_utf8(&data).is_err() {
            bail!("instructions must be UTF-8 text");
        }
        let flagged = flagged_name.or_else(|| looks_like_token(&data));
        let shared = flagged.is_none() || self.report.entry.include.contains(rel);
        self.row(rel.to_string(), data.len() as u64, flagged, shared);
        if shared {
            self.counts.bytes += data.len() as u64;
            if self.counts.bytes > MAX_TOTAL {
                bail!("too much to share (limit {} MiB)", MAX_TOTAL >> 20);
            }
            sink(
                rel,
                Item::File {
                    data: &data,
                    executable,
                },
            )?;
        }
        Ok(())
    }

    fn children(&mut self, rel: &str, real: &Path, sink: &mut Sink<'_>) -> Result<()> {
        let mut names = vec![];
        for entry in fs::read_dir(real)? {
            match entry?.file_name().into_string() {
                Ok(n) => names.push(n),
                Err(n) => self
                    .report
                    .notes
                    .push(format!("{}: name is not UTF-8", Path::new(&n).display())),
            }
        }
        names.sort();
        for name in names {
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if name == ".DS_Store" {
                continue;
            }
            if name == ".git" || name == "node_modules" {
                self.report.notes.push(format!("{child}: skipped"));
                continue;
            }
            // Every child, not only links: a folder can be swapped for one.
            let Ok(at) = real.join(&name).canonicalize() else {
                self.report.notes.push(format!("{child}: broken link"));
                continue;
            };
            if let Err(e) = self.guard.check(&at) {
                self.report.notes.push(format!("{child}: {e:#}"));
                continue;
            }
            let meta = fs::metadata(&at)?;
            self.visit(&child, &name, &at, &meta, sink)?;
        }
        Ok(())
    }

    fn row(&mut self, path: String, bytes: u64, flagged: Option<&str>, shared: bool) {
        self.report.files.push(FileReport {
            path,
            bytes,
            flagged: flagged.map(String::from),
            shared,
        });
    }

    fn count(&mut self) -> Result<()> {
        self.counts.entries += 1;
        if self.counts.entries > MAX_ENTRIES {
            bail!("too many files and folders (limit {MAX_ENTRIES})");
        }
        Ok(())
    }
}

fn walk(
    guard: &Guard,
    entry: &SharedFile,
    counts: &mut Counts,
    sink: &mut Sink<'_>,
) -> EntryReport {
    let before = *counts;
    let mut walk = Walk {
        guard,
        counts: &mut *counts,
        report: EntryReport {
            entry: entry.clone(),
            error: None,
            files: vec![],
            notes: vec![],
        },
        above: vec![],
    };
    let result = walk.root(sink);
    let mut report = walk.report;
    if let Err(e) = result {
        report.error = Some(format!("{e:#}"));
        for f in &mut report.files {
            f.shared = false;
        }
        // Nothing of it is shared, so it does not use up the limits.
        *counts = before;
    }
    report
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into())
}

/// Read a canonical path, failing if it changed since it was checked.
fn read_checked(real: &Path, limit: u64) -> Result<(Vec<u8>, bool)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(real)
        .context("cannot be read")?;
    let meta = file.metadata()?;
    let now = real.canonicalize()?;
    let at = fs::metadata(&now)?;
    if !meta.is_file() || now != real || at.dev() != meta.dev() || at.ino() != meta.ino() {
        bail!("changed while it was read");
    }
    let mut data = vec![];
    file.take(limit + 1).read_to_end(&mut data)?;
    if data.len() as u64 > limit {
        bail!("too large (limit {} KiB)", limit >> 10);
    }
    Ok((data, meta.mode() & 0o111 != 0))
}

/// Access tokens and private keys of common services. A reminder, not a
/// guarantee.
fn looks_like_token(data: &[u8]) -> Option<&'static str> {
    /// Prefix, and the fewest characters that follow it in a real token.
    const PREFIXES: [(&[u8], usize); 20] = [
        (b"sk-ant-", 20),
        (b"sk-proj-", 20),
        (b"glpat-", 20),
        (b"xoxa-", 20),
        (b"xoxb-", 20),
        (b"xoxp-", 20),
        (b"xoxs-", 20),
        (b"sk_live_", 20),
        (b"rk_live_", 20),
        (b"ghp_", 36),
        (b"gho_", 36),
        (b"ghu_", 36),
        (b"ghs_", 36),
        (b"ghr_", 36),
        (b"npm_", 36),
        (b"github_pat_", 30),
        (b"hf_", 30),
        (b"AIza", 35),
        (b"AKIA", 16),
        (b"ASIA", 16),
    ];
    const KEY: &[u8] = b"PRIVATE KEY-----";
    let in_token = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-';
    for i in 0..data.len() {
        let rest = &data[i..];
        if rest.starts_with(KEY) {
            let before = &data[i.saturating_sub(40)..i];
            if before.windows(11).any(|w| w == b"-----BEGIN ") {
                return Some("it contains a private key");
            }
        }
        if i > 0 && in_token(&data[i - 1]) {
            continue;
        }
        for (prefix, min) in PREFIXES {
            let Some(tail) = rest.strip_prefix(prefix) else {
                continue;
            };
            // AWS key ids are upper case; this keeps ordinary words out.
            let aws = prefix == b"AKIA" || prefix == b"ASIA";
            let run: Vec<u8> = tail
                .iter()
                .take_while(|b| {
                    if aws {
                        b.is_ascii_uppercase() || b.is_ascii_digit()
                    } else {
                        in_token(b)
                    }
                })
                .take(min)
                .copied()
                .collect();
            if run.len() == min && run.iter().any(u8::is_ascii_digit) {
                return Some("it contains what looks like an access token");
            }
        }
    }
    None
}

/// What `files` would share now.
pub fn report(guard: &Guard, files: &[SharedFile]) -> FilesReport {
    let mut counts = Counts::default();
    FilesReport {
        entries: files
            .iter()
            .map(|f| walk(guard, f, &mut counts, &mut |_, _| Ok(())))
            .collect(),
    }
}

fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    fs::set_permissions(path, Permissions::from_mode(mode))
}

/// Write a file, keeping its inode if it exists.
fn put(path: &Path, data: &[u8], mode: u32) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    f.write_all(data)?;
    set_mode(path, mode)?;
    Ok(())
}

fn folder(path: &Path, mode: u32) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("creating {}", path.display()))?;
    set_mode(path, mode)?;
    Ok(())
}

fn remove(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Copy the entries into `dir` (from [`dir`]). Returns warnings about what was
/// left out. The note is written separately, by [`write_note`].
///
/// Only the owner can enter `dir`, which keeps the copies private on the host.
/// What is inside is readable by any user, for the sandbox's sake.
pub fn write(dir: &Path, guard: &Guard, files: &[SharedFile]) -> Result<Vec<String>> {
    if let Some(session) = dir.parent() {
        folder(session, 0o700)?;
    }
    folder(dir, 0o700)?;
    let reference = dir.join(FILES_DIR);
    folder(&reference, 0o755)?;
    let docs = dir.join(DOCS_DIR);
    folder(&docs, 0o755)?;
    for (name, text) in DOC_FILES {
        put(&docs.join(name), text.as_bytes(), 0o644)?;
    }

    let staging = dir.join("new");
    remove(&staging)?;
    folder(&staging, 0o755)?;
    let mut warnings = vec![];
    let mut used = HashSet::new();
    let mut own = String::new();
    let mut counts = Counts::default();
    for entry in files {
        let shown = entry.path.display();
        let report = match entry.kind {
            SharedKind::Reference => {
                let name = safe_name(&name_of(&entry.path));
                // Ignoring case, as macOS disks do.
                let lower = name.to_lowercase();
                let unique = unique_name(&mut used, &lower);
                let top = staging.join(if unique == lower { name } else { unique });
                let report = walk(guard, entry, &mut counts, &mut |rel, item| {
                    let at = if rel.is_empty() {
                        top.clone()
                    } else {
                        top.join(rel)
                    };
                    match item {
                        Item::Folder => folder(&at, 0o755),
                        Item::File { data, executable } => {
                            put(&at, data, if executable { 0o755 } else { 0o644 })
                        }
                    }
                });
                if report.error.is_some() {
                    remove(&top)?;
                }
                report
            }
            SharedKind::Instructions => walk(guard, entry, &mut counts, &mut |_, item| {
                if let Item::File { data, .. } = item {
                    let name = name_of(&entry.path);
                    let text = String::from_utf8_lossy(data);
                    own.push_str(&format!("## From {name}\n\n{}\n\n", text.trim_end()));
                }
                Ok(())
            }),
        };
        if let Some(e) = &report.error {
            warnings.push(format!("{shown}: not shared: {e}"));
            continue;
        }
        let left_out: Vec<&str> = report
            .files
            .iter()
            .filter(|f| !f.shared)
            .map(|f| f.path.as_str())
            .collect();
        if !left_out.is_empty() {
            let names: Vec<&str> = left_out.iter().copied().filter(|p| !p.is_empty()).collect();
            let which = if names.is_empty() {
                String::new()
            } else {
                format!(" ({})", names.join(", "))
            };
            warnings.push(format!(
                "{shown}: left out because it looks secret{which}; to share it anyway, \
                 include it in Settings or with `fortling files add --include`"
            ));
        }
    }

    for old in fs::read_dir(&reference)? {
        remove(&old?.path())?;
    }
    for new in fs::read_dir(&staging)? {
        let new = new?;
        fs::rename(new.path(), reference.join(new.file_name()))?;
    }
    remove(&staging)?;
    put(&dir.join(OWN), own.as_bytes(), 0o600)?;
    if !ready(dir) {
        put(&dir.join(NOTE), b"", 0o644)?;
    }
    Ok(warnings)
}

/// Text from outside, on one line.
fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Write the note about this session, followed by the user's instructions.
pub fn write_note(dir: &Path, spec: &ResolvedSpec, sandbox: &SandboxSpec) -> Result<()> {
    let preset = match spec.preset {
        Preset::Strict => "strict",
        Preset::Standard => "standard",
        Preset::Open => "open",
    };
    let egress = &spec.network.egress;
    let network = if egress.default == EgressDefault::Allow {
        "any host can be reached.".to_string()
    } else if egress.allow.is_empty() {
        "no host can be reached.".to_string()
    } else {
        let hosts: Vec<String> = egress.allow.iter().map(|h| clean(h)).collect();
        format!("only these hosts can be reached: {}.", hosts.join(", "))
    };
    let mounts: String = sandbox
        .mounts
        .iter()
        .map(|m| {
            let access = if m.readonly {
                "read-only"
            } else {
                "read-write"
            };
            format!("- `{}` ({access})\n", clean(&m.target))
        })
        .collect();
    let secrets = if spec.secrets.is_empty() {
        "No secrets are set for this session.".to_string()
    } else {
        let names: Vec<String> = spec.secrets.keys().map(|n| clean(n)).collect();
        format!(
            "The secrets in the environment ({}) are placeholders. The proxy puts the real \
             value into requests to the hosts each one is bound to. The real values cannot be \
             read from the sandbox.",
            names.join(", ")
        )
    };
    let mut shared = vec![];
    for entry in fs::read_dir(dir.join(FILES_DIR))? {
        let name = entry?.file_name();
        shared.push(format!(
            "- `{REFERENCE}/{}`\n",
            clean(&name.to_string_lossy())
        ));
    }
    shared.sort();
    let shared = if shared.is_empty() {
        "None.\n".to_string()
    } else {
        shared.concat()
    };
    let mut note = format!(
        "# Working in fortling\n\n\
         This session runs in a sandbox made by fortling, which runs AI coding agents in a \
         container with limited access to the user's computer and the network. fortling writes \
         this note for each session.\n\n\
         ## This session\n\n\
         - Preset: {preset}\n\
         - Network: {network}\n\
         - {secrets}\n\
         - Kept across restarts: `{WORKSPACE}`, the home folder `{HOME}` and the package cache \
         `{CACHE}`. `/tmp` is not kept.\n\n\
         Mounted from the host:\n\n{mounts}\n\
         ## Getting more access\n\n\
         Access is set in `agent.yaml`, which is read-only in the sandbox. When something is \
         blocked, give the user the exact lines to add. For a host, add it to the list at \
         `network.egress.allow`, or if the file has no such list:\n\n\
         ```yaml\nnetwork:\n  egress:\n    allow+: [example.com]\n```\n\n\
         A change that widens access applies only after the user approves it, in the fortling \
         app or with `fortling up`.\n\n\
         ## Documentation\n\n\
         The schema of `agent.yaml` and the docs of the installed version are in `{DOCS}`.\n\n\
         ## The user's reference files\n\n{shared}"
    );
    let own = fs::read_to_string(dir.join(OWN)).unwrap_or_default();
    if !own.is_empty() {
        note.push_str("\n# The user's instructions\n\n");
        note.push_str(&own);
    }
    put(&dir.join(NOTE), note.as_bytes(), 0o644)
}

/// Entries as saved: absolute paths, each once.
pub fn normalize(files: Vec<SharedFile>, home: Option<&Path>) -> Result<Vec<SharedFile>> {
    let mut seen = BTreeSet::new();
    let mut out = vec![];
    for mut f in files {
        if let (Ok(rest), Some(home)) = (f.path.strip_prefix("~"), home) {
            f.path = if rest.as_os_str().is_empty() {
                home.to_path_buf()
            } else {
                home.join(rest)
            };
        }
        if !f.path.is_absolute() {
            bail!("{}: not an absolute path", f.path.display());
        }
        if seen.insert(f.path.clone()) {
            out.push(f);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::symlink;

    struct Home {
        _tmp: tempfile::TempDir,
        home: PathBuf,
        state: PathBuf,
    }

    impl Home {
        fn new() -> Home {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let home = root.join("home");
            let state = root.join("state");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&state).unwrap();
            Home {
                _tmp: tmp,
                home,
                state,
            }
        }

        fn file(&self, rel: &str, text: &str) -> PathBuf {
            let p = self.home.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
            p
        }

        fn guard(&self) -> Guard {
            Guard::new(Some(&self.home), &self.state)
        }

        fn check(&self, entry: SharedFile) -> EntryReport {
            report(&self.guard(), &[entry]).entries.remove(0)
        }

        fn write(&self, entries: &[SharedFile]) -> (PathBuf, Vec<String>) {
            let d = dir(&self.state, "fortling-test");
            let warnings = write(&d, &self.guard(), entries).unwrap();
            (d, warnings)
        }
    }

    fn entry(path: &Path, kind: SharedKind) -> SharedFile {
        SharedFile {
            path: path.to_path_buf(),
            kind,
            include: BTreeSet::new(),
        }
    }

    fn reference(path: &Path) -> SharedFile {
        entry(path, SharedKind::Reference)
    }

    fn shared(r: &EntryReport) -> Vec<&str> {
        r.files
            .iter()
            .filter(|f| f.shared)
            .map(|f| f.path.as_str())
            .collect()
    }

    #[test]
    fn credential_locations_and_parents_are_refused() {
        let h = Home::new();
        h.file(".ssh/config", "x");
        h.file(".config/gh/hosts.yml", "x");
        for p in [
            h.home.clone(),
            h.home.join(".ssh"),
            h.home.join(".ssh/config"),
            h.home.join(".config"),
            h.state.clone(),
        ] {
            let r = h.check(reference(&p));
            assert!(r.error.is_some(), "{}: {r:?}", p.display());
        }
    }

    #[test]
    fn only_the_listed_instruction_files_are_excepted() {
        let h = Home::new();
        let ok = h.file(".claude/CLAUDE.md", "be brief");
        let no = h.file(".claude/settings.json", "{}");
        assert_eq!(h.check(entry(&ok, SharedKind::Instructions)).error, None);
        assert!(h.check(reference(&no)).error.is_some());
    }

    #[test]
    fn an_excepted_name_linking_to_a_credential_is_refused() {
        let h = Home::new();
        let key = h.file(".ssh/id_rsa", "key");
        fs::create_dir_all(h.home.join(".claude")).unwrap();
        let link = h.home.join(".claude/CLAUDE.md");
        symlink(&key, &link).unwrap();
        assert!(
            h.check(entry(&link, SharedKind::Instructions))
                .error
                .is_some()
        );
    }

    #[test]
    fn a_linked_credential_folder_is_still_refused() {
        let h = Home::new();
        let real = h.file("dotfiles/claude/history.jsonl", "x");
        symlink(h.home.join("dotfiles/claude"), h.home.join(".claude")).unwrap();
        assert!(h.check(reference(&real)).error.is_some());
        assert!(h.check(reference(&h.home.join("dotfiles"))).error.is_some());
    }

    #[test]
    fn links_are_followed_only_to_allowed_targets() {
        let h = Home::new();
        h.file("notes/a.md", "a");
        let other = h.file("other/b.md", "b");
        let key = h.file(".aws/config", "x");
        symlink(&other, h.home.join("notes/b.md")).unwrap();
        symlink(&key, h.home.join("notes/c.md")).unwrap();
        symlink(h.home.join("gone"), h.home.join("notes/d.md")).unwrap();
        let r = h.check(reference(&h.home.join("notes")));
        assert_eq!(shared(&r), ["a.md", "b.md"]);
        assert_eq!(r.notes.len(), 2, "{:?}", r.notes);
    }

    #[test]
    fn link_loops_end() {
        let h = Home::new();
        h.file("notes/sub/a.md", "a");
        symlink(h.home.join("notes"), h.home.join("notes/sub/again")).unwrap();
        let r = h.check(reference(&h.home.join("notes")));
        assert_eq!(r.error, None);
        assert_eq!(shared(&r), ["sub/a.md"]);
        assert_eq!(r.notes, ["sub/again: link loop"]);
    }

    #[test]
    fn flagged_files_are_left_out_unless_included() {
        let h = Home::new();
        h.file("notes/.env", "A=1");
        h.file("notes/ok.md", "ok");
        let token = format!("token: ghp_{}", "a1".repeat(18));
        h.file("notes/token.md", &token);
        let mut e = reference(&h.home.join("notes"));
        assert_eq!(shared(&h.check(e.clone())), ["ok.md"]);
        let (d, warnings) = h.write(std::slice::from_ref(&e));
        assert!(!d.join("files/notes/.env").exists());
        assert!(
            warnings.iter().any(|w| w.contains(".env, token.md")),
            "{warnings:?}"
        );
        e.include.insert(".env".into());
        let (d, _) = h.write(&[e]);
        assert!(d.join("files/notes/.env").is_file());
        assert!(!d.join("files/notes/token.md").exists());
    }

    #[test]
    fn tokens_are_recognized() {
        let digits = "0123456789".repeat(4);
        for t in [
            format!("sk-ant-oat01-{digits}"),
            format!("key=\"ghp_{digits}\""),
            format!("AKIA{}", "A1B2C3D4E5F6G7H8"),
            format!("-----BEGIN OPENSSH {} KEY-----", "PRIVATE"),
        ] {
            assert!(looks_like_token(t.as_bytes()).is_some(), "{t}");
        }
        for t in [
            "sk-ant-...",
            "use a ghp_ token",
            "ghp_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx",
            "task-proj-0123456789012345678901234567890",
            "ASIAN FOOD 2026",
        ] {
            assert_eq!(looks_like_token(t.as_bytes()), None, "{t}");
        }
    }

    #[test]
    fn instruction_limits_are_reported() {
        let h = Home::new();
        let big = h.file("big.md", &"a".repeat((MAX_INSTRUCTIONS + 1) as usize));
        let r = h.check(entry(&big, SharedKind::Instructions));
        assert!(r.error.unwrap().contains("too large"));
        let folder = h.home.clone().join("notes");
        fs::create_dir_all(&folder).unwrap();
        let r = h.check(entry(&folder, SharedKind::Instructions));
        assert!(r.error.unwrap().contains("must be a file"));
    }

    #[test]
    fn same_names_stay_apart() {
        let h = Home::new();
        let a = h.file("a/Guide.md", "a");
        let b = h.file("b/guide.md", "b");
        let (d, _) = h.write(&[reference(&a), reference(&b)]);
        assert_eq!(fs::read_to_string(d.join("files/Guide.md")).unwrap(), "a");
        assert_eq!(fs::read_to_string(d.join("files/guide-2.md")).unwrap(), "b");
    }

    #[test]
    fn rewriting_keeps_what_is_mounted() {
        let h = Home::new();
        let a = h.file("a.md", "a");
        let inode = |p: &Path| fs::metadata(p).unwrap().ino();
        let (d, _) = h.write(&[reference(&a)]);
        let (files, note) = (inode(&d.join(FILES_DIR)), inode(&d.join(NOTE)));
        let (d, _) = h.write(&[]);
        assert_eq!(inode(&d.join(FILES_DIR)), files);
        assert_eq!(inode(&d.join(NOTE)), note);
        assert!(!d.join("files/a.md").exists());
        assert_eq!(fs::metadata(&d).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn targets_are_fixed() {
        assert_eq!(
            target("claude-code").as_deref(),
            Some("/etc/claude-code/CLAUDE.md")
        );
        assert_eq!(target("codex"), Some(format!("{HOME}/.codex/AGENTS.md")));
        assert_eq!(target("custom"), None);
        for name in fortling_spec::catalog::builtin().agents.keys() {
            assert!(target(name).is_some(), "{name}");
        }
    }
}
