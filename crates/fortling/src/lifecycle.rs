//! CLI commands that talk to the daemon.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use fortling::client::{Client, Reply, error_from};
use fortling::daemon::{Config, Daemon, describe_changes, human_bytes};
use fortling_api::files::{EntryReport, FilesReport, FilesUpdate, SharedFile, SharedKind};
use fortling_api::{
    NeedsApproval, Phase, SessionStatus, TermSize, UpRequest, UpResponse, agent, exec,
};
use futures_util::{SinkExt, StreamExt};
use hyper::{Method, StatusCode};
use tokio::io::AsyncReadExt;
use tokio_tungstenite::tungstenite::Message;

/// The daemon's client; it starts the daemon if none is running (D71).
fn client() -> Result<Client> {
    Ok(Client::new(fortling::paths::socket()?).start_with(std::env::current_exe()?))
}

/// After an update the old daemon keeps running, because restarting it ends
/// the agents' terminals: say so, and leave the moment to the person.
async fn warn_if_outdated(c: &Client) {
    if let Ok(v) = c.version().await
        && v.version != env!("CARGO_PKG_VERSION")
    {
        eprintln!(
            "warning: the running daemon is fortling {}, this is {}; `fortling daemon restart` switches (it ends running agents' terminals)",
            v.version,
            env!("CARGO_PKG_VERSION")
        );
    }
}

pub async fn daemon_stop() -> Result<()> {
    println!(
        "{}",
        if client()?.shutdown().await? {
            "daemon stopped (sandboxes keep running)"
        } else {
            "no daemon is running"
        }
    );
    Ok(())
}

pub async fn daemon_restart() -> Result<()> {
    let c = client()?;
    c.shutdown().await?;
    let v = c.version().await?;
    println!("daemon running: fortling {} (pid {})", v.version, v.pid);
    Ok(())
}

pub async fn daemon() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "fortling=info,warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let socket = fortling::paths::socket()?;
    let state_dir = fortling::paths::state_dir()?;
    // Before reading any state: a daemon being replaced may still write it.
    // Clients that connect now wait until it serves.
    let listener = fortling::server::bind(&socket).await?;
    let tick_ms = std::env::var("FORTLING_TICK_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    let registry = fortling::default_registry()?;
    // A custom proxy image is the caller's to provide; otherwise Start makes
    // the helper image this build knows how to (D66).
    let (proxy_image, helper) = match std::env::var("FORTLING_PROXY_IMAGE")
        .ok()
        .filter(|v| !v.is_empty())
    {
        Some(image) => (image, None),
        None => match fortling::helpers::HelperImage::for_this_build() {
            Some(h) => {
                tracing::info!("helper binaries: {}", h.origin());
                (h.tag.clone(), Some(h))
            }
            None => {
                tracing::warn!(
                    "this fortling carries no helper binaries and its source tree is gone: Start needs {} to exist (scripts/build-images.sh)",
                    fortling::daemon::default_proxy_image()
                );
                (fortling::daemon::default_proxy_image(), None)
            }
        },
    };
    let test_upstream_roots_pem = match std::env::var_os("FORTLING_TEST_UPSTREAM_CA_FILE") {
        Some(p) => {
            tracing::warn!(file = ?p, "tests only: egress proxies will also trust this CA for upstream TLS");
            Some(
                std::fs::read_to_string(&p)
                    .with_context(|| format!("{}", Path::new(&p).display()))?,
            )
        }
        None => None,
    };
    let d = Daemon::new(
        Config {
            state_dir: state_dir.clone(),
            tick: Duration::from_millis(tick_ms),
            home: fortling::paths::home(),
            proxy_image,
            helper,
            secrets: std::sync::Arc::new(fortling_secrets::SystemStore),
            test_upstream_roots_pem,
            catalog_keys: vec![],
            activity_poll: Duration::from_millis(
                std::env::var("FORTLING_ACTIVITY_MS")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(2000),
            ),
        },
        registry,
    )?;
    start_previews(&d).await;
    d.spawn_background()?;
    tracing::info!(socket = %socket.display(), state = %state_dir.display(), drivers = ?d.registry().names(), "fortling daemon listening");
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let serve = fortling::server::serve(d.clone(), listener);
    tokio::select! {
        r = serve => r?,
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
        _ = async {
            d.shutdown_requested().await;
            // Let the reply to the request out first.
            tokio::time::sleep(Duration::from_millis(100)).await;
        } => {}
    }
    tracing::info!("shutting down");
    let _ = std::fs::remove_file(&socket);
    Ok(())
}

/// The preview server: 127.0.0.1 only, port `FORTLING_PREVIEW_PORT` (default 7770,
/// `0` picks a free one, `off` disables). A taken port disables previews with a
/// warning rather than stopping the daemon.
async fn start_previews(d: &std::sync::Arc<fortling::daemon::Daemon>) {
    let port = match std::env::var("FORTLING_PREVIEW_PORT").ok().as_deref() {
        Some("off") => {
            tracing::info!("previews disabled (FORTLING_PREVIEW_PORT=off)");
            return;
        }
        Some(p) => match p.parse::<u16>() {
            Ok(p) => p,
            Err(_) => {
                tracing::warn!("FORTLING_PREVIEW_PORT={p} is not a port; previews disabled");
                return;
            }
        },
        None => fortling::preview::DEFAULT_PORT,
    };
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("previews disabled: cannot listen on 127.0.0.1:{port}: {e}");
            return;
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    d.previews().set_port(port);
    tracing::info!("previews at http://<session>-<port>.localhost:{port}/");
    let d = d.clone();
    tokio::spawn(async move {
        if let Err(e) = fortling::preview::serve(d, listener).await {
            tracing::error!("preview server stopped: {e:#}");
        }
    });
}

/// `fortling previews`: the dev servers of this repo's sandbox.
pub async fn previews(spec_path: &Path, json: bool) -> Result<()> {
    let id = fortling_api::session_id(spec_path);
    let list: Vec<fortling_api::Preview> = client()?
        .expect::<(), _>(Method::GET, &format!("/v1/sessions/{id}/previews"), None)
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    if list.is_empty() {
        println!("{id}: no dev servers listening yet");
    }
    for p in list {
        let mut notes = vec![];
        if !p.rewrite_host {
            notes.push("host rewrite off");
        }
        if p.loopback_only {
            notes.push("loopback only");
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join(", "))
        };
        println!("{:>5}  {}{notes}", p.port, p.url);
    }
    Ok(())
}

pub async fn up(spec_path: &Path, profile: Option<String>, yes: bool) -> Result<()> {
    let c = client()?;
    warn_if_outdated(&c).await;
    let mut req = UpRequest {
        spec_path: spec_path.to_path_buf(),
        profile,
        approve: None,
    };
    loop {
        match c
            .call::<_, UpResponse>(Method::POST, "/v1/up", Some(&req))
            .await?
        {
            Reply::Ok(r) => {
                for a in &r.actions {
                    println!("{}: {a}", r.session.id);
                }
                for w in &r.warnings {
                    eprintln!("warning: {w}");
                }
                print_status(&r.session);
                return Ok(());
            }
            Reply::Status(StatusCode::CONFLICT, body) if req.approve.is_none() => {
                let n: NeedsApproval = serde_json::from_slice(&body)?;
                eprintln!(
                    "{} would get more access than {}:",
                    n.session,
                    if is_new(&c, &n.session).await {
                        "the standard preset grants"
                    } else {
                        "it has now"
                    }
                );
                for line in describe_changes(&n.changes) {
                    eprintln!("  {line}");
                }
                if !yes && !confirm("Apply these changes?")? {
                    bail!("not applied");
                }
                req.approve = Some(n.digest);
            }
            Reply::Status(StatusCode::CONFLICT, _) => {
                bail!("agent.yaml changed while you were approving; run `fortling up` again")
            }
            Reply::Status(s, body) => return Err(error_from(s, &body)),
        }
    }
}

async fn is_new(c: &Client, id: &str) -> bool {
    !matches!(
        c.call::<(), SessionStatus>(Method::GET, &format!("/v1/sessions/{id}"), None)
            .await,
        Ok(Reply::Ok(_))
    )
}

fn confirm(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        bail!("approval needed and stdin is not a terminal (re-run with --yes to approve)");
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

pub async fn status(spec_path: Option<&Path>, json: bool) -> Result<()> {
    let c = client()?;
    warn_if_outdated(&c).await;
    let sessions: Vec<SessionStatus> = match spec_path {
        Some(p) => {
            let id = fortling_api::session_id(p);
            match c
                .call::<(), SessionStatus>(Method::GET, &format!("/v1/sessions/{id}"), None)
                .await?
            {
                Reply::Ok(s) => vec![s],
                Reply::Status(StatusCode::NOT_FOUND, _) => {
                    if !json {
                        println!("no session for {} (run `fortling up`)", p.display());
                    }
                    vec![]
                }
                Reply::Status(s, b) => return Err(error_from(s, &b)),
            }
        }
        None => c.expect::<(), _>(Method::GET, "/v1/sessions", None).await?,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&sessions)?);
    } else {
        for s in &sessions {
            print_status(s);
        }
    }
    Ok(())
}

fn print_status(s: &SessionStatus) {
    let phase = format!("{:?}", s.phase).to_lowercase();
    println!("{}  {phase}", s.id);
    println!(
        "  spec       {}{}",
        s.spec_path.display(),
        s.profile
            .as_ref()
            .map(|p| format!(" (profile {p})"))
            .unwrap_or_default()
    );
    println!(
        "  sandbox    {} via {} ({})",
        s.sandbox_id
            .as_deref()
            .map(|i| &i[..i.len().min(12)])
            .unwrap_or("-"),
        s.driver,
        s.isolation
    );
    println!("  image      {}", s.image);
    println!(
        "  resources  cpus {}, memory {}, timeout {}",
        s.cpus,
        human_bytes(s.memory_bytes),
        human_secs(s.timeout_secs)
    );
    if s.phase == Phase::Running
        && let Some(exp) = s.expires_at
    {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        println!("  expires    in {}", human_secs(exp.saturating_sub(now)));
    }
    if let Some(p) = &s.pending {
        let why = match p.reason {
            fortling_api::PendingReason::NeedsApproval => {
                "edits to agent.yaml widen access: run `fortling up` to review"
            }
            fortling_api::PendingReason::NeedsRestart => {
                "edits to agent.yaml need a restart: run `fortling up` to apply"
            }
            fortling_api::PendingReason::Invalid => {
                "agent.yaml no longer validates; the last good spec stays applied"
            }
        };
        println!("  pending    {why}");
        for line in describe_changes(&p.changes) {
            println!("             {line}");
        }
    }
    if let Some(e) = &s.last_error {
        println!("  error      {e}");
    }
}

fn human_secs(s: u64) -> String {
    match s {
        s if s >= 3600 && s % 3600 == 0 => format!("{}h", s / 3600),
        s if s >= 3600 => format!("{}h{}m", s / 3600, (s % 3600) / 60),
        s if s >= 60 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

pub async fn stop(spec_path: &Path) -> Result<()> {
    let id = fortling_api::session_id(spec_path);
    let s: SessionStatus = client()?
        .expect::<(), _>(Method::POST, &format!("/v1/sessions/{id}/stop"), None)
        .await?;
    print_status(&s);
    Ok(())
}

pub async fn logs(
    spec_path: &Path,
    tail: usize,
    category: Option<String>,
    json: bool,
) -> Result<()> {
    let id = fortling_api::session_id(spec_path);
    let filter = category.map(|c| format!("&type={c}")).unwrap_or_default();
    let entries: Vec<serde_json::Value> = client()?
        .expect::<(), _>(
            Method::GET,
            &format!("/v1/sessions/{id}/log?tail={tail}{filter}"),
            None,
        )
        .await?;
    for e in entries {
        if json {
            println!("{e}");
        } else {
            println!("{}", format_log_entry(&e));
        }
    }
    Ok(())
}

/// One log entry as a line for people.
pub fn format_log_entry(e: &serde_json::Value) -> String {
    let s = |k: &str| e.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let ts = e.get("ts").and_then(|v| v.as_u64()).unwrap_or(0) / 1000;
    let time = format!(
        "{:02}:{:02}:{:02}",
        (ts / 3600) % 24,
        (ts / 60) % 60,
        ts % 60
    );
    let allowed = e.get("allowed").and_then(|v| v.as_bool());
    let verdict = match allowed {
        Some(true) => "allowed",
        Some(false) => "BLOCKED",
        None => "",
    };
    match s("kind") {
        "dns" => format!(
            "{time} {verdict:7} dns   {} {}  ({})",
            s("qtype"),
            s("name"),
            s("rule")
        ),
        "tls" => {
            let host = e.get("host").and_then(|v| v.as_str()).unwrap_or("?");
            let mode = e.get("mode").and_then(|v| v.as_str()).unwrap_or("-");
            format!("{time} {verdict:7} tls   {host} [{mode}]  ({})", s("rule"))
        }
        "http" => {
            let status = e
                .get("status")
                .and_then(|v| v.as_u64())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let secrets: Vec<String> = e
                .get("secrets")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let sec = if secrets.is_empty() {
                String::new()
            } else {
                format!(" secrets: {}", secrets.join(","))
            };
            format!(
                "{time} {verdict:7} http  {} {}{} {status}{sec}  ({})",
                s("method"),
                s("host"),
                s("path"),
                s("rule")
            )
        }
        "warning" => format!("{time} warning {}", s("message")),
        "command" => {
            let who = match (s("source"), s("via")) {
                ("sandbox", _) => "shell",
                (_, "exec") => "exec",
                _ => "agent",
            };
            let extra = match (s("event"), e.get("exit").and_then(|v| v.as_i64())) {
                ("started", _) => " (started)".to_string(),
                ("exited", Some(c)) => format!(" (exited {c})"),
                ("exited", None) => " (exited)".to_string(),
                _ => String::new(),
            };
            let cmd = s("cmd").replace('\n', " ⏎ ");
            format!("{time} command {who:5} {cmd}{extra}")
        }
        "file" => match e.get("count").and_then(|v| v.as_u64()) {
            Some(n) => format!("{time} file    {n} changes under {}", s("path")),
            None => format!("{time} file    {:<6} {}", s("op"), s("path")),
        },
        "attach" => format!(
            "{time} attach  {} ({} bytes)",
            s("path"),
            e.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0)
        ),
        _ => format!("{time} {e}"),
    }
}

/// Copy files and folders into the sandbox and print where the agent finds each one.
pub async fn send(spec_path: &Path, files: &[PathBuf], yes: bool) -> Result<()> {
    use fortling::client::attach::Sent;
    let id = fortling_api::session_id(spec_path);
    let c = client()?;
    let mut sent = c.send_paths(&id, files, yes).await?;
    if let Sent::MayHoldCredentials(names) = &sent {
        let more = names.len().saturating_sub(10);
        let mut list = names[..names.len() - more].join(", ");
        if more > 0 {
            list += &format!(" and {more} more");
        }
        if !std::io::stdin().is_terminal() {
            bail!("not sent: {list} may hold credentials (re-run with --yes to send anyway)");
        }
        eprint!(
            "{list} may hold credentials, which the agent could then read. Send anyway? [y/N] "
        );
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            bail!("not sent");
        }
        sent = c.send_paths(&id, files, true).await?;
    }
    if let Sent::Done {
        paths,
        notes,
        folder,
    } = sent
    {
        for path in paths {
            println!("{path}");
        }
        // Not on stdout, which holds only paths.
        for note in notes {
            eprintln!("{note}");
        }
        if folder {
            eprintln!("The folder is a copy: later changes to it or by the agent are not shared.");
        }
    }
    Ok(())
}

pub async fn down(spec_path: &Path, purge: bool) -> Result<()> {
    let id = fortling_api::session_id(spec_path);
    let path = if purge {
        format!("/v1/sessions/{id}/down?purge=1")
    } else {
        format!("/v1/sessions/{id}/down")
    };
    let r: fortling_api::DownResponse =
        client()?.expect::<(), _>(Method::POST, &path, None).await?;
    println!("{id}: removed");
    for v in r.removed_volumes {
        println!("{id}: removed volume {v}");
    }
    if !purge {
        println!("{id}: kept its home and package caches (fortling down --purge removes them)");
    }
    Ok(())
}

async fn files_report() -> Result<FilesReport> {
    client()?
        .expect::<(), _>(Method::GET, "/v1/files", None)
        .await
}

fn print_entry(e: &EntryReport) {
    let kind = match e.entry.kind {
        SharedKind::Instructions => "instructions",
        SharedKind::Reference => "reference",
    };
    println!("{kind:<12} {}", e.entry.path.display());
    if let Some(error) = &e.error {
        println!("  not shared: {error}");
        return;
    }
    for f in &e.files {
        let name = if f.path.is_empty() {
            "(itself)"
        } else {
            &f.path
        };
        match (&f.flagged, f.shared) {
            (Some(why), true) => println!("  {name}: shared although {why}"),
            (Some(why), false) => println!("  {name}: left out, {why}"),
            (None, _) => println!("  {name}"),
        }
    }
    for note in &e.notes {
        println!("  {note}");
    }
}

/// `fortling files`: what is shared.
pub async fn files_list(json: bool) -> Result<()> {
    let report = files_report().await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.entries.is_empty() {
        println!("nothing is shared (fortling files add <path>)");
    } else {
        report.entries.iter().for_each(print_entry);
    }
    Ok(())
}

pub async fn files_add(
    paths: &[PathBuf],
    instructions: bool,
    include: &[PathBuf],
    yes: bool,
) -> Result<()> {
    let kind = if instructions {
        SharedKind::Instructions
    } else {
        SharedKind::Reference
    };
    let paths = paths
        .iter()
        .map(std::path::absolute)
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut added: Vec<SharedFile> = paths
        .iter()
        .map(|path| SharedFile {
            path: path.clone(),
            kind,
            include: Default::default(),
        })
        .collect();
    for file in include {
        let file = std::path::absolute(file)?;
        let Some((entry, rest)) = added.iter_mut().find_map(|e| {
            let rest = file.strip_prefix(&e.path).ok()?.to_path_buf();
            Some((e, rest))
        }) else {
            bail!("{}: not inside a path being added", file.display());
        };
        let mut key = rest.to_string_lossy().into_owned();
        if !key.is_empty() && file.is_dir() {
            key.push('/');
        }
        entry.include.insert(key);
    }
    let mut files: Vec<SharedFile> = files_report()
        .await?
        .entries
        .into_iter()
        .map(|e| e.entry)
        .collect();
    for mut new in added {
        match files.iter_mut().find(|f| f.path == new.path) {
            Some(old) => {
                new.include.extend(old.include.iter().cloned());
                *old = new;
            }
            None => files.push(new),
        }
    }
    let update = FilesUpdate { files };
    let report: FilesReport = client()?
        .expect(Method::POST, "/v1/files/check", Some(&update))
        .await?;
    for e in report
        .entries
        .iter()
        .filter(|e| paths.contains(&e.entry.path))
    {
        print_entry(e);
        if let Some(error) = &e.error {
            bail!("{}: {error}", e.entry.path.display());
        }
    }
    eprintln!("{}", fortling_api::files::WARNING);
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("not saved (re-run with --yes to save without asking)");
        }
        eprint!("Share these? [y/N] ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            bail!("not saved");
        }
    }
    client()?
        .expect::<_, FilesReport>(Method::PUT, "/v1/files", Some(&update))
        .await?;
    println!("saved: sessions pick this up at their next `fortling up`");
    Ok(())
}

pub async fn files_remove(paths: &[PathBuf]) -> Result<()> {
    let mut files: Vec<SharedFile> = files_report()
        .await?
        .entries
        .into_iter()
        .map(|e| e.entry)
        .collect();
    for path in paths {
        let path = std::path::absolute(path)?;
        let before = files.len();
        files.retain(|f| f.path != path);
        if files.len() == before {
            bail!("{}: not shared", path.display());
        }
    }
    client()?
        .expect::<_, FilesReport>(Method::PUT, "/v1/files", Some(&FilesUpdate { files }))
        .await?;
    println!("removed: sessions pick this up at their next `fortling up`");
    Ok(())
}

/// `fortling auth`: each agent's sign-in.
pub async fn auth_status(json: bool) -> Result<()> {
    let list: Vec<fortling_api::AgentAuthStatus> = client()?
        .expect::<(), _>(Method::GET, "/v1/auth", None)
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    for a in list {
        let state = match &a.selected {
            Some(id) => {
                let c = a.credentials.iter().find(|c| &c.id == id);
                match c {
                    Some(c) if c.stored => format!("connected: {} ({})", c.label, c.env),
                    Some(c) => format!(
                        "{}: not stored (fortling auth connect {} --credential {})",
                        c.label, a.agent, c.id
                    ),
                    None => "connected".into(),
                }
            }
            None => format!("not connected (fortling auth connect {})", a.agent),
        };
        println!("{:<12} {state}", a.agent);
        if !a.pending_hosts.is_empty() {
            println!(
                "{:<12} an agent catalog update would also send it to {}: approve at the next `fortling up`",
                "",
                a.pending_hosts.join(", ")
            );
        }
    }
    Ok(())
}

pub async fn auth_set(
    agent: &str,
    credential: Option<String>,
    value: Option<String>,
) -> Result<()> {
    let credential = match credential {
        Some(c) => c,
        None => {
            let list: Vec<fortling_api::AgentAuthStatus> = client()?
                .expect::<(), _>(Method::GET, "/v1/auth", None)
                .await?;
            list.into_iter()
                .find(|a| a.agent == agent)
                .and_then(|a| a.credentials.into_iter().next())
                .map(|c| c.id)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "'{agent}' has no sign-in in the agent catalog (`fortling catalog`)"
                    )
                })?
        }
    };
    let a: fortling_api::AgentAuthStatus = client()?
        .expect(
            Method::PUT,
            &format!("/v1/auth/{agent}"),
            Some(&fortling_api::AuthUpdate {
                credential: Some(credential),
                value,
            }),
        )
        .await?;
    let c = a
        .selected
        .as_ref()
        .and_then(|id| a.credentials.iter().find(|c| &c.id == id));
    if let Some(c) = c {
        println!(
            "{}: using {}; sent only to {}. Sessions pick it up at their next `fortling up`.",
            a.agent,
            c.label,
            a.hosts.join(", ")
        );
        if !c.stored {
            println!(
                "  nothing is stored for it yet: fortling auth connect {} --credential {}",
                a.agent, c.id
            );
        }
    }
    Ok(())
}

pub async fn auth_disconnect(agent: &str) -> Result<()> {
    client()?
        .expect::<_, fortling_api::AgentAuthStatus>(
            Method::PUT,
            &format!("/v1/auth/{agent}"),
            Some(&fortling_api::AuthUpdate::default()),
        )
        .await?;
    println!("{agent}: disconnected (the keychain item is kept)");
    Ok(())
}

/// `fortling agents`: installed and (with `latest`) newest agent CLI versions.
pub async fn agents(latest: bool, json: bool) -> Result<()> {
    let path = if latest {
        "/v1/agents?latest=1"
    } else {
        "/v1/agents"
    };
    let list: Vec<fortling_api::AgentInfo> =
        client()?.expect::<(), _>(Method::GET, path, None).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    for a in list {
        let current = a.current.as_deref().unwrap_or("not installed");
        match a.latest {
            Some(l) if a.current.as_deref() != Some(l.as_str()) => {
                println!(
                    "{:<12} {current:<14} (latest {l}: fortling agents update {})",
                    a.name, a.name
                )
            }
            Some(_) => println!("{:<12} {current:<14} (latest)", a.name),
            None => println!("{:<12} {current}", a.name),
        }
    }
    Ok(())
}

/// `fortling agents update <name> [--version V]`.
pub async fn update_agent(name: &str, version: Option<String>) -> Result<()> {
    eprintln!(
        "installing {name} {} (can take a few minutes)…",
        version.as_deref().unwrap_or("(latest)")
    );
    let r: fortling_api::AgentUpdated = client()?
        .expect(
            Method::POST,
            &format!("/v1/agents/{name}/update"),
            Some(&fortling_api::AgentUpdate { version }),
        )
        .await?;
    for a in &r.actions {
        println!("{a}");
    }
    println!(
        "{name} {} is now the default; sessions switch at their next `fortling up` (repos that pin agent.version keep theirs)",
        r.agent.current.unwrap_or_default()
    );
    Ok(())
}

/// Restores the terminal when dropped.
struct RawMode;

impl RawMode {
    fn enable() -> Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

fn term_size() -> Option<TermSize> {
    crossterm::terminal::size()
        .ok()
        .map(|(cols, rows)| TermSize { cols, rows })
}

pub async fn exec(spec_path: &Path, cmd: Vec<String>, tty: bool, stdin: bool) -> Result<i64> {
    let id = fortling_api::session_id(spec_path);
    let ws = client()?
        .websocket(&format!("/v1/sessions/{id}/exec"))
        .await?;
    let (mut tx, mut rx) = ws.split();
    let start = exec::Start {
        cmd,
        tty,
        stdin,
        size: if tty { term_size() } else { None },
    };
    tx.send(Message::Text(serde_json::to_string(&start)?.into()))
        .await?;

    let _raw = if tty && std::io::stdin().is_terminal() {
        Some(RawMode::enable()?)
    } else {
        None
    };

    // stdin and resize → daemon.
    let input = tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        let mut stdin_reader = tokio::io::stdin();
        #[cfg(unix)]
        let mut winch =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change()).ok();
        loop {
            #[cfg(unix)]
            let resized = async {
                match winch.as_mut() {
                    Some(w) => w.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                n = stdin_reader.read(&mut buf), if stdin => match n {
                    Ok(0) | Err(_) => {
                        let _ = tx.send(Message::Text(serde_json::to_string(&exec::ClientMsg::Eof).unwrap().into())).await;
                        // Keep the task alive for resizes; stdin is done.
                        if !tty { break; }
                        std::future::pending::<()>().await;
                    }
                    Ok(n) => {
                        if tx.send(Message::Binary(buf[..n].to_vec().into())).await.is_err() { break; }
                    }
                },
                _ = resized => {
                    if let Some(size) = term_size() {
                        let m = serde_json::to_string(&exec::ClientMsg::Resize(size)).unwrap();
                        if tx.send(Message::Text(m.into())).await.is_err() { break; }
                    }
                }
            }
        }
        std::future::pending::<()>().await;
    });

    // Output ← daemon.
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut code = None;
    while let Some(msg) = rx.next().await {
        match msg.context("exec connection")? {
            Message::Binary(b) if !b.is_empty() => {
                let (w, data): (&mut dyn Write, _) = if b[0] == exec::STDERR {
                    (&mut stderr, &b[1..])
                } else {
                    (&mut stdout, &b[1..])
                };
                w.write_all(data)?;
                w.flush()?;
            }
            Message::Text(t) => match serde_json::from_str::<exec::ServerMsg>(&t)? {
                exec::ServerMsg::Exit(c) => {
                    code = Some(c.unwrap_or(-1));
                    break;
                }
                exec::ServerMsg::Error(e) => {
                    input.abort();
                    drop(_raw);
                    bail!("{e}");
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }
    input.abort();
    code.context("exec ended without an exit code")
}

/// Detach key for `fortling attach` (Ctrl-]), as in telnet.
pub const DETACH_KEY: u8 = 0x1d;

/// `fortling attach`: share the agent's terminal until Ctrl-] (or stdin EOF when
/// not a terminal). The agent keeps running after we detach.
pub async fn attach(spec_path: &Path) -> Result<()> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let id = fortling_api::session_id(spec_path);
    let ws = client()?
        .websocket(&format!("/v1/sessions/{id}/agent"))
        .await?;
    let (mut tx, mut rx) = ws.split();
    let tty = std::io::stdin().is_terminal();
    let attach = agent::Attach {
        size: if tty { term_size() } else { None },
    };
    tx.send(Message::Text(serde_json::to_string(&attach)?.into()))
        .await?;

    // The first reply says whether attaching worked.
    let running = Arc::new(AtomicBool::new(false));
    match rx.next().await {
        Some(Ok(Message::Text(t))) => match serde_json::from_str::<agent::ServerMsg>(&t)? {
            agent::ServerMsg::Attached(s) => {
                running.store(s.running, Ordering::SeqCst);
                if tty {
                    eprint!("[attached to {id}; Ctrl-] detaches, the agent keeps running]\r\n");
                }
            }
            agent::ServerMsg::Error(e) => bail!("{e}"),
            other => bail!("unexpected reply from the daemon: {other:?}"),
        },
        _ => bail!("the daemon closed the agent terminal"),
    }
    let _raw = if tty { Some(RawMode::enable()?) } else { None };

    let input_running = running.clone();
    let input = tokio::spawn(async move {
        let mut buf = vec![0u8; 8192];
        let mut stdin = tokio::io::stdin();
        #[cfg(unix)]
        let mut winch =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change()).ok();
        loop {
            #[cfg(unix)]
            let resized = async {
                match winch.as_mut() {
                    Some(w) => w.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                n = stdin.read(&mut buf) => {
                    let n = match n { Ok(0) | Err(_) => return, Ok(n) => n };
                    let data = &buf[..n];
                    if tty && let Some(i) = data.iter().position(|&b| b == DETACH_KEY) {
                        if i > 0 {
                            let _ = tx.send(Message::Binary(data[..i].to_vec().into())).await;
                        }
                        return;
                    }
                    let msg = if !input_running.load(Ordering::SeqCst) {
                        if !data.contains(&b'\r') && !data.contains(&b'\n') { continue; }
                        Message::Text(serde_json::to_string(&agent::ClientMsg::Restart).unwrap().into())
                    } else {
                        Message::Binary(data.to_vec().into())
                    };
                    if tx.send(msg).await.is_err() { return; }
                }
                _ = resized => {
                    if let Some(size) = term_size() {
                        let m = serde_json::to_string(&agent::ClientMsg::Resize(size)).unwrap();
                        if tx.send(Message::Text(m.into())).await.is_err() { return; }
                    }
                }
            }
        }
    });

    let mut stdout = std::io::stdout();
    let output = async {
        while let Some(msg) = rx.next().await {
            match msg.context("agent terminal connection")? {
                Message::Binary(b) => {
                    stdout.write_all(&b)?;
                    stdout.flush()?;
                }
                Message::Text(t) => match serde_json::from_str::<agent::ServerMsg>(&t)? {
                    agent::ServerMsg::Started(_) => running.store(true, Ordering::SeqCst),
                    agent::ServerMsg::Exited { .. } => {
                        running.store(false, Ordering::SeqCst);
                        if tty {
                            stdout.write_all(b"[Enter restarts the agent; Ctrl-] detaches]\r\n")?;
                            stdout.flush()?;
                        }
                    }
                    agent::ServerMsg::Error(e) => bail!("{e}"),
                    agent::ServerMsg::Attached(_) => {}
                },
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok(())
    };
    let mut input = input;
    let result = tokio::select! {
        r = output => r,
        _ = &mut input => Ok(()),
    };
    input.abort();
    drop(_raw);
    if tty && result.is_ok() {
        eprintln!("\n[detached from {id}; `fortling attach` reconnects]");
    }
    result
}
