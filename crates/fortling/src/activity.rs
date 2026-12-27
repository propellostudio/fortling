//! The session log (M6): one JSONL file per session, `<state>/logs/<id>.jsonl`.
//!
//! Every line is an object with `ts` (unix millis), `source` and `kind`:
//!
//! | kind | source | what |
//! |---|---|---|
//! | `dns`, `tls`, `http` | `egress` | network requests, allowed and blocked, with the `rule` that decided; `http.secrets` names the secrets swapped in (never values) |
//! | `warning` | `egress` | something the proxy wants surfaced |
//! | `command` | `fortling` | `via: exec` (`fortling exec`) or `via: agent` (the agent started or exited), seen by the daemon |
//! | `command` | `sandbox` | `via: shell`: a `bash -c` command, reported from inside the sandbox (best effort: the agent can turn it off or forge it) |
//! | `file` | `workspace` | a change under the workspace on the host (`op`: create, modify, remove; `many` with a `count` for bursts) |
//! | `attach` | `fortling` | a file or folder a person copied into the sandbox (`name`, `path` there, `bytes`) |
//!
//! Nothing here enforces anything; the log is for people to see what happened.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use base64::Engine;
use fortling_driver::{ExecOutput, ExecRequest, SandboxDriver};
use futures_util::StreamExt;
use serde_json::{Map, Value, json};

/// A log file is rotated to `<id>.jsonl.1` past this size.
pub const MAX_LOG_BYTES: u64 = 32 << 20;
/// Longest command text kept.
pub const MAX_COMMAND: usize = 4096;
/// More file changes than this in one batch are summarized per top-level entry.
pub const MAX_FILES_PER_BATCH: usize = 50;
/// How long file changes are collected before they are written.
pub const FILE_BATCH: Duration = Duration::from_millis(1000);

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The sessions' log files.
pub struct Log {
    dir: PathBuf,
    /// Serializes appends so lines never interleave.
    write: StdMutex<()>,
    /// Each session's real secret values (name, value), redacted from every
    /// entry: a person may type one into a command, or a file may be named
    /// after one. Memory only.
    secrets: StdMutex<HashMap<String, Vec<(String, String)>>>,
}

impl Log {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("logs"),
            write: StdMutex::new(()),
            secrets: StdMutex::default(),
        }
    }

    /// The values to redact for session `id` (name → value), replacing any before.
    pub fn set_secrets(&self, id: &str, values: &HashMap<String, String>) {
        let mut list: Vec<(String, String)> = values
            .iter()
            .filter(|(_, v)| v.len() >= MIN_REDACT)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        // Longest first, so a value containing another is redacted whole.
        list.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
        self.secrets.lock().unwrap().insert(id.to_string(), list);
    }

    pub fn forget_secrets(&self, id: &str) {
        self.secrets.lock().unwrap().remove(id);
    }

    pub fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    /// Append one entry, stamped with `ts` (now, unless `entry` has one) and `source`.
    pub fn append(&self, id: &str, source: &str, entry: Value) {
        if let Err(e) = self.try_append(id, source, entry) {
            tracing::warn!(session = id, "cannot write the session log: {e:#}");
        }
    }

    fn try_append(&self, id: &str, source: &str, entry: Value) -> Result<()> {
        let mut out = Map::new();
        let ts = entry
            .get("ts")
            .and_then(Value::as_u64)
            .unwrap_or_else(now_ms);
        out.insert("ts".into(), ts.into());
        out.insert("source".into(), source.into());
        if let Value::Object(o) = entry {
            for (k, v) in o {
                if k != "ts" && k != "source" {
                    out.insert(k, v);
                }
            }
        }
        let mut out = Value::Object(out);
        if let Some(list) = self.secrets.lock().unwrap().get(id) {
            redact(&mut out, list);
        }
        let mut line = serde_json::to_vec(&out)?;
        line.push(b'\n');
        let _guard = self.write.lock().unwrap();
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path(id);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
            std::fs::rename(&path, path.with_extension("jsonl.1"))?;
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(&line)?;
        Ok(())
    }

    /// The last `n` entries, optionally only those in `category` (see [`category`]).
    pub fn tail(&self, id: &str, n: usize, category: Option<&str>) -> Result<Vec<Value>> {
        tail_file(&self.path(id), n, category)
    }

    /// Remove the session's log files.
    pub fn remove(&self, id: &str) {
        let p = self.path(id);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(p.with_extension("jsonl.1"));
    }
}

/// Values shorter than this are not redacted (they would match everywhere).
const MIN_REDACT: usize = 6;

/// Replace each secret value in every string of `v` with `[secret NAME]`.
fn redact(v: &mut Value, list: &[(String, String)]) {
    match v {
        Value::String(s) => {
            for (name, value) in list {
                if s.contains(value.as_str()) {
                    *s = s.replace(value.as_str(), &format!("[secret {name}]"));
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| redact(x, list)),
        Value::Object(o) => o.values_mut().for_each(|x| redact(x, list)),
        _ => {}
    }
}

/// The drawer's filter categories an entry belongs to: `command`, `file`,
/// `network` (dns, tls, http), `secret` (requests that carried a secret),
/// `blocked` (network requests that were refused), `warning`.
pub fn categories(e: &Value) -> Vec<&'static str> {
    let kind = e.get("kind").and_then(Value::as_str).unwrap_or("");
    let mut out = vec![];
    match kind {
        "command" => out.push("command"),
        "file" | "attach" => out.push("file"),
        "dns" | "tls" | "http" => {
            out.push("network");
            if e.get("secrets")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
            {
                out.push("secret");
            }
            if e.get("allowed").and_then(Value::as_bool) == Some(false) {
                out.push("blocked");
            }
        }
        "warning" => out.push("warning"),
        _ => {}
    }
    out
}

/// Reads at most this much from the end of a log for a tail.
const TAIL_WINDOW: u64 = 4 << 20;

fn tail_file(path: &Path, n: usize, category: Option<&str>) -> Result<Vec<Value>> {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let len = f.metadata()?.len();
    let start = len.saturating_sub(TAIL_WINDOW);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = vec![];
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // probably cut in the middle
    }
    let mut out: Vec<Value> = lines
        .iter()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|e| category.is_none_or(|c| categories(e).contains(&c)))
        .take(n)
        .collect();
    out.reverse();
    Ok(out)
}

/// A command line for people: arguments quoted only when needed.
pub fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if !a.is_empty()
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@+%".contains(c))
            {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

// ---- commands reported from inside the sandbox ---------------------------

/// Where the sandbox's bash hook leaves one file per command.
pub const COMMANDS_DIR: &str = "/tmp/.fortling-commands";

/// Installed in agent layers as `BASH_ENV`, so every non-interactive bash
/// (`bash -c`, `bash -lc`: how agents run commands) notes its command line.
/// One file per command, written then renamed so a reader never sees half.
pub const BASH_HOOK: &str = r#"# fortling: note each `bash -c` command for the session log (fortling M6).
# It runs inside the sandbox, so it is a record, not a control.
if [ -n "${BASH_EXECUTION_STRING:-}" ]; then
  __fortling_d=/tmp/.fortling-commands
  { [ -d "$__fortling_d" ] || (umask 077; mkdir -p "$__fortling_d"); } 2>/dev/null
  __fortling_f="$__fortling_d/${EPOCHREALTIME/./}-$$"
  { printf '%s\0%s' "$PWD" "$BASH_EXECUTION_STRING" > "$__fortling_f.tmp" \
    && mv -f "$__fortling_f.tmp" "$__fortling_f.cmd"; } 2>/dev/null
  unset __fortling_d __fortling_f
fi
"#;

/// Reads up to 200 noted commands, one line each (`<name> <base64>`), and
/// removes them. Run with `sh`, which does not read `BASH_ENV`.
pub const COLLECT_SCRIPT: &str = r#"cd /tmp/.fortling-commands 2>/dev/null || exit 0
n=0
for f in *.cmd; do
  [ -f "$f" ] || continue
  n=$((n+1)); [ "$n" -gt 200 ] && break
  printf '%s ' "$f"; base64 -w0 < "$f"; echo
  rm -f "$f"
done"#;

/// Parse [`COLLECT_SCRIPT`]'s output into log entries.
pub fn parse_collected(out: &str) -> Vec<Value> {
    let mut entries: Vec<(u64, Value)> = vec![];
    for line in out.lines() {
        let Some((name, b64)) = line.split_once(' ') else {
            continue;
        };
        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
            continue;
        };
        let micros: u64 = name
            .split('-')
            .next()
            .and_then(|m| m.parse().ok())
            .unwrap_or(0);
        let ts = if micros > 0 { micros / 1000 } else { now_ms() };
        let (cwd, cmd) = match raw.iter().position(|&b| b == 0) {
            Some(i) => (&raw[..i], &raw[i + 1..]),
            None => (&b""[..], &raw[..]),
        };
        let cmd = String::from_utf8_lossy(cmd);
        if cmd.trim().is_empty() {
            continue;
        }
        let mut e = json!({
            "ts": ts,
            "kind": "command",
            "via": "shell",
            "cmd": truncate(cmd.trim(), MAX_COMMAND),
        });
        let cwd = String::from_utf8_lossy(cwd);
        if !cwd.is_empty() {
            e["cwd"] = truncate(&cwd, 1024).into();
        }
        entries.push((ts, e));
    }
    entries.sort_by_key(|(ts, _)| *ts);
    entries.into_iter().map(|(_, e)| e).collect()
}

/// Collect the commands noted in a running sandbox since the last call.
pub async fn collect_commands(driver: &dyn SandboxDriver, id: &str) -> Result<Vec<Value>> {
    let req = ExecRequest {
        cmd: vec!["sh".into(), "-c".into(), COLLECT_SCRIPT.into()],
        tty: false,
        size: None,
        env: BTreeMap::new(),
        workdir: None,
        stdin: false,
    };
    let mut s = driver.exec(id, req).await?;
    let mut out = vec![];
    while let Some(chunk) = s.output.next().await {
        if let Ok(ExecOutput::Stdout(b)) = chunk {
            out.extend_from_slice(&b);
            if out.len() > 4 << 20 {
                break;
            }
        }
    }
    Ok(parse_collected(&String::from_utf8_lossy(&out)))
}

// ---- workspace file changes ---------------------------------------------

/// What one notify event means for the log, if anything.
fn op_of(kind: &notify::EventKind) -> Option<&'static str> {
    use notify::EventKind as K;
    use notify::event::{ModifyKind, RenameMode};
    match kind {
        K::Create(_) => Some("create"),
        K::Remove(_) => Some("remove"),
        K::Modify(ModifyKind::Metadata(_)) => None,
        K::Modify(ModifyKind::Name(RenameMode::From)) => Some("remove"),
        K::Modify(ModifyKind::Name(RenameMode::To)) => Some("create"),
        K::Modify(_) => Some("modify"),
        _ => None,
    }
}

/// Paths not worth logging: git's own bookkeeping.
fn ignored(rel: &Path) -> bool {
    rel.components()
        .next()
        .is_some_and(|c| c.as_os_str() == ".git")
}

/// Whether a change to `rel` may change a page a dev server serves. Data,
/// logs and caches are left out: a server that writes them on each request
/// would otherwise reload its own page forever.
fn page_source(rel: &Path) -> bool {
    const EXTENSIONS: &[&str] = &[
        "astro", "cjs", "css", "ejs", "erb", "gif", "hbs", "htm", "html", "ico", "j2", "jinja",
        "jpeg", "jpg", "js", "jsx", "less", "md", "mdx", "mjs", "php", "png", "py", "rb", "sass",
        "scss", "svelte", "svg", "ts", "tsx", "twig", "vue", "webp",
    ];
    let skipped = rel.components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        c.starts_with('.') || matches!(&*c, "node_modules" | "target" | "__pycache__")
    });
    !skipped
        && rel
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Turn one batch of (path, op) into entries: one per path (first op wins
/// over later modifies, so create+modify is a create), or per top-level entry
/// with a count when the batch is large.
pub fn summarize(root: &Path, changes: &[(PathBuf, &'static str)]) -> Vec<Value> {
    let mut per_path: BTreeMap<String, &'static str> = BTreeMap::new();
    for (p, op) in changes {
        let Ok(rel) = p.strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() || ignored(rel) {
            continue;
        }
        let rel = rel.to_string_lossy().to_string();
        match per_path.get(&rel) {
            Some(&"create") if *op == "modify" => {}
            Some(&"create") if *op == "remove" => {
                per_path.remove(&rel); // came and went
            }
            _ => {
                per_path.insert(rel, op);
            }
        }
    }
    if per_path.len() <= MAX_FILES_PER_BATCH {
        return per_path
            .into_iter()
            .map(|(path, op)| json!({"kind": "file", "op": op, "path": path}))
            .collect();
    }
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for path in per_path.keys() {
        let top = match path.split_once('/') {
            Some((t, _)) => format!("{t}/"),
            None => path.clone(),
        };
        *groups.entry(top).or_default() += 1;
    }
    groups
        .into_iter()
        .map(|(path, count)| {
            if count == 1 && !path.ends_with('/') {
                json!({"kind": "file", "op": per_path[&path], "path": path})
            } else {
                json!({"kind": "file", "op": "many", "path": path, "count": count})
            }
        })
        .collect()
}

/// Per-session recursive watchers on the workspace.
#[derive(Default)]
pub struct Workspaces {
    watchers: StdMutex<HashMap<String, (PathBuf, notify::RecommendedWatcher)>>,
    /// Batches with a [`page_source`] change, per session.
    page_changes: Arc<StdMutex<HashMap<String, u64>>>,
}

impl Workspaces {
    /// Watch `root` for session `id` (replacing a watch on another root).
    pub fn watch(&self, log: Arc<Log>, id: &str, root: &Path) {
        use notify::Watcher;
        let mut map = self.watchers.lock().unwrap();
        if map.get(id).is_some_and(|(r, _)| r == root) {
            return;
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(PathBuf, &'static str)>();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res
                && let Some(op) = op_of(&ev.kind)
            {
                for p in ev.paths {
                    let _ = tx.send((p, op));
                }
            }
        });
        let mut watcher = match watcher {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(session = id, "cannot watch the workspace: {e}");
                return;
            }
        };
        if let Err(e) = watcher.watch(root, notify::RecursiveMode::Recursive) {
            tracing::warn!(session = id, root = %root.display(), "cannot watch the workspace: {e}");
            return;
        }
        let session = id.to_string();
        let root_c = root.to_path_buf();
        let page_changes = self.page_changes.clone();
        tokio::spawn(async move {
            // Ends when the watcher (and with it the sender) is dropped.
            while let Some(first) = rx.recv().await {
                tokio::time::sleep(FILE_BATCH).await;
                let mut batch = vec![first];
                while let Ok(c) = rx.try_recv() {
                    batch.push(c);
                }
                if batch
                    .iter()
                    .any(|(p, _)| p.strip_prefix(&root_c).is_ok_and(page_source))
                {
                    *page_changes
                        .lock()
                        .unwrap()
                        .entry(session.clone())
                        .or_default() += 1;
                }
                for e in summarize(&root_c, &batch) {
                    log.append(&session, "workspace", e);
                }
            }
        });
        map.insert(id.to_string(), (root.to_path_buf(), watcher));
    }

    /// Goes up as page source files change in the session's workspace.
    pub fn page_changes(&self, id: &str) -> u64 {
        self.page_changes
            .lock()
            .unwrap()
            .get(id)
            .copied()
            .unwrap_or(0)
    }

    pub fn forget(&self, id: &str) {
        self.page_changes.lock().unwrap().remove(id);
        self.watchers.lock().unwrap().remove(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_page_sources_reload_a_preview() {
        for yes in ["index.html", "src/App.svelte", "public/logo.PNG", "app.py"] {
            assert!(page_source(Path::new(yes)), "{yes}");
        }
        for no in [
            "db.sqlite",
            "server.log",
            "data.json",
            "Makefile",
            ".next/server/page.js",
            "node_modules/.vite/deps/a.js",
            "pkg/__pycache__/a.py",
        ] {
            assert!(!page_source(Path::new(no)), "{no}");
        }
    }

    #[test]
    fn appends_and_tails_with_categories() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path());
        assert!(log.tail("s", 10, None).unwrap().is_empty());
        log.append(
            "s",
            "egress",
            json!({"kind": "dns", "name": "x.com", "allowed": false, "rule": "default deny"}),
        );
        log.append(
            "s",
            "egress",
            json!({"kind": "http", "host": "api.x.com", "allowed": true, "secrets": ["K"]}),
        );
        log.append(
            "s",
            "workspace",
            json!({"kind": "file", "op": "create", "path": "a.txt", "ts": 5}),
        );
        let all = log.tail("s", 10, None).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[2]["ts"], 5);
        assert_eq!(all[2]["source"], "workspace");
        assert_eq!(
            log.tail("s", 10, Some("blocked")).unwrap()[0]["name"],
            "x.com"
        );
        assert_eq!(
            log.tail("s", 10, Some("secret")).unwrap()[0]["host"],
            "api.x.com"
        );
        assert_eq!(log.tail("s", 10, Some("network")).unwrap().len(), 2);
        assert_eq!(log.tail("s", 1, None).unwrap()[0]["kind"], "file");
        // A forged source or kind in an entry cannot change the stamped source.
        log.append(
            "s",
            "sandbox",
            json!({"kind": "command", "source": "fortling"}),
        );
        assert_eq!(log.tail("s", 1, None).unwrap()[0]["source"], "sandbox");
    }

    #[test]
    fn secret_values_never_reach_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path());
        log.set_secrets(
            "s",
            &HashMap::from([
                ("KEY".to_string(), "sk-REAL-123456".to_string()),
                ("SHORT".to_string(), "abc".to_string()),
            ]),
        );
        log.append("s", "fortling", json!({"kind": "command", "cmd": "grep -r 'sk-REAL-123456' /", "nested": ["x sk-REAL-123456"]}));
        log.append(
            "s",
            "workspace",
            json!({"kind": "file", "op": "create", "path": "sk-REAL-123456.txt"}),
        );
        let raw = std::fs::read_to_string(log.path("s")).unwrap();
        assert!(!raw.contains("sk-REAL-123456"), "{raw}");
        assert!(raw.contains("grep -r '[secret KEY]' /"), "{raw}");
        log.forget_secrets("s");
        log.append(
            "s",
            "fortling",
            json!({"kind": "command", "cmd": "sk-REAL-123456"}),
        );
        assert!(
            std::fs::read_to_string(log.path("s"))
                .unwrap()
                .contains("sk-REAL-123456")
        );
    }

    #[test]
    fn collected_commands_parse() {
        let b = |s: &[u8]| base64::engine::general_purpose::STANDARD.encode(s);
        let out = format!(
            "1766160000123456-42.cmd {}\n1766160000000001-7.cmd {}\ngarbage\nx.cmd !!!\n1-1.cmd {}\n",
            b(b"/workspace\0npm test"),
            b(b"/workspace/app\0git status\n"),
            b(b"/w\0   "),
        );
        let e = parse_collected(&out);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0]["cmd"], "git status");
        assert_eq!(e[0]["cwd"], "/workspace/app");
        assert_eq!(e[0]["ts"], 1766160000000u64);
        assert_eq!(e[1]["cmd"], "npm test");
        let long = "x".repeat(10_000);
        let e = parse_collected(&format!("1-1.cmd {}\n", b(format!("/\0{long}").as_bytes())));
        assert!(e[0]["cmd"].as_str().unwrap().len() <= MAX_COMMAND + 3);
    }

    #[test]
    fn file_batches_are_summarized() {
        let root = Path::new("/r");
        let p = |s: &str| root.join(s);
        let e = summarize(
            root,
            &[
                (p("a.txt"), "create"),
                (p("a.txt"), "modify"),
                (p("b.txt"), "modify"),
                (p("tmp~"), "create"),
                (p("tmp~"), "remove"),
                (p(".git/index"), "modify"),
                ("/elsewhere/x".into(), "modify"),
            ],
        );
        assert_eq!(
            e,
            [
                json!({"kind": "file", "op": "create", "path": "a.txt"}),
                json!({"kind": "file", "op": "modify", "path": "b.txt"}),
            ]
        );
        let mut many: Vec<(PathBuf, &str)> = (0..300)
            .map(|i| (p(&format!("node_modules/p{i}/index.js")), "create"))
            .collect();
        many.push((p("package.json"), "modify"));
        let e = summarize(root, &many);
        assert_eq!(
            e,
            [
                json!({"kind": "file", "op": "many", "path": "node_modules/", "count": 300}),
                json!({"kind": "file", "op": "modify", "path": "package.json"}),
            ]
        );
    }

    #[test]
    fn shell_join_quotes_only_when_needed() {
        let a = |v: &[&str]| shell_join(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(a(&["ls", "-la", "/workspace"]), "ls -la /workspace");
        assert_eq!(
            a(&["sh", "-c", "echo 'hi' there"]),
            r#"sh -c 'echo '\''hi'\'' there'"#
        );
    }

    #[test]
    fn the_bash_hook_notes_commands() {
        // Runs the real hook with the host's bash, into a temp dir.
        let dir = tempfile::tempdir().unwrap();
        let hook = dir.path().join("hook.sh");
        let notes = dir.path().join("notes");
        std::fs::write(
            &hook,
            BASH_HOOK.replace(COMMANDS_DIR, notes.to_str().unwrap()),
        )
        .unwrap();
        let status = std::process::Command::new("bash")
            .args(["-c", "echo hi >/dev/null"])
            .env("BASH_ENV", &hook)
            .current_dir(dir.path())
            .status();
        let Ok(status) = status else {
            return; // no bash here
        };
        assert!(status.success());
        let files: Vec<_> = std::fs::read_dir(&notes).unwrap().flatten().collect();
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().to_string_lossy().to_string();
        assert!(name.ends_with(".cmd"), "{name}");
        let body = std::fs::read(files[0].path()).unwrap();
        let line = format!(
            "{name} {}\n",
            base64::engine::general_purpose::STANDARD.encode(&body)
        );
        let e = parse_collected(&line);
        assert_eq!(e[0]["cmd"], "echo hi >/dev/null");
        assert_eq!(
            e[0]["cwd"],
            dir.path().canonicalize().unwrap().to_str().unwrap()
        );
    }
}
