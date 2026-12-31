//! The daemon's HTTP/JSON + WebSocket API on a Unix socket.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use fortling_api::files::{FilesReport, FilesUpdate};
use fortling_api::{ErrorBody, UpRequest, Version, agent, exec};
use fortling_driver::ExecOutput;
use futures_util::{SinkExt, StreamExt};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;

use crate::daemon::{Daemon, UpError};

type AppState = Arc<Daemon>;

fn err(status: StatusCode, e: impl std::fmt::Display) -> Response {
    (
        status,
        Json(ErrorBody {
            error: e.to_string(),
        }),
    )
        .into_response()
}

pub fn router(daemon: Arc<Daemon>) -> Router {
    Router::new()
        .route("/v1/version", get(version))
        .route("/v1/shutdown", post(shutdown))
        .route("/v1/up", post(up))
        .route("/v1/sessions", get(list))
        .route("/v1/sessions/{id}", get(status))
        .route("/v1/sessions/{id}/stop", post(stop))
        .route("/v1/sessions/{id}/down", post(down))
        .route("/v1/agents", get(agents))
        .route("/v1/auth", get(auth))
        .route("/v1/files", get(files).put(set_files))
        .route("/v1/files/check", post(check_files))
        .route("/v1/auth/{agent}", put(set_auth))
        .route("/v1/github/{owner}/{repo}", get(github).put(set_github))
        .route("/v1/agents/{name}/update", post(update_agent))
        .route("/v1/sessions/{id}/exec", get(exec_ws))
        .route("/v1/sessions/{id}/agent", get(agent_ws))
        .route("/v1/sessions/{id}/log", get(log))
        .route(
            "/v1/sessions/{id}/attachments",
            post(attach).layer(DefaultBodyLimit::max(fortling_api::attach::MAX_BODY)),
        )
        .route("/v1/sessions/{id}/previews", get(previews))
        .route("/v1/sessions/{id}/previews/{port}", post(set_preview))
        .with_state(daemon)
}

async fn version(State(d): State<AppState>) -> Json<Version> {
    Json(Version {
        version: env!("CARGO_PKG_VERSION").into(),
        api: fortling_api::API_VERSION.into(),
        drivers: d.registry().names(),
        preview_port: d.previews().port(),
        pid: std::process::id(),
    })
}

async fn shutdown(State(d): State<AppState>) -> Json<()> {
    d.request_shutdown();
    Json(())
}

async fn up(State(d): State<AppState>, Json(req): Json<UpRequest>) -> Response {
    match d.up(req).await {
        Ok(r) => Json(r).into_response(),
        Err(UpError::NeedsApproval(n)) => (StatusCode::CONFLICT, Json(n)).into_response(),
        Err(UpError::Invalid(e)) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
        Err(UpError::Failed(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn list(State(d): State<AppState>) -> Response {
    Json(d.list().await).into_response()
}

async fn status(State(d): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match d.status(&id).await {
        Some(s) => Json(s).into_response(),
        None => err(StatusCode::NOT_FOUND, format!("no session '{id}'")),
    }
}

async fn stop(State(d): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    match d.stop(&id).await {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => err(StatusCode::NOT_FOUND, format!("no session '{id}'")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

#[derive(serde::Deserialize)]
struct DownQuery {
    #[serde(default)]
    purge: Option<u8>,
}

async fn down(
    State(d): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<DownQuery>,
) -> Response {
    match d.down_with(&id, q.purge == Some(1)).await {
        Ok(Some(removed_volumes)) => {
            Json(fortling_api::DownResponse { removed_volumes }).into_response()
        }
        Ok(None) => err(StatusCode::NOT_FOUND, format!("no session '{id}'")),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

#[derive(serde::Deserialize)]
struct AgentsQuery {
    #[serde(default)]
    latest: Option<u8>,
}

async fn agents(State(d): State<AppState>, Query(q): Query<AgentsQuery>) -> Response {
    match d.agents(q.latest == Some(1)).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, format!("{e:#}")),
    }
}

fn files_reply(r: anyhow::Result<FilesReport>) -> Response {
    match r {
        Ok(r) => Json(r).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn files(State(d): State<AppState>) -> Response {
    files_reply(d.files().await)
}

async fn set_files(State(d): State<AppState>, Json(body): Json<FilesUpdate>) -> Response {
    files_reply(d.set_files(body).await)
}

async fn check_files(State(d): State<AppState>, Json(body): Json<FilesUpdate>) -> Response {
    files_reply(d.check_files(body).await)
}

async fn auth(State(d): State<AppState>) -> Response {
    match d.auth().await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn set_auth(
    State(d): State<AppState>,
    UrlPath(agent): UrlPath<String>,
    Json(body): Json<fortling_api::AuthUpdate>,
) -> Response {
    match d.set_auth(&agent, body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn github(
    State(d): State<AppState>,
    UrlPath((owner, repo)): UrlPath<(String, String)>,
) -> Response {
    match d.github(&format!("{owner}/{repo}")).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn set_github(
    State(d): State<AppState>,
    UrlPath((owner, repo)): UrlPath<(String, String)>,
    Json(body): Json<fortling_api::GithubUpdate>,
) -> Response {
    match d.set_github(&format!("{owner}/{repo}"), body).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

async fn update_agent(
    State(d): State<AppState>,
    UrlPath(name): UrlPath<String>,
    Json(body): Json<fortling_api::AgentUpdate>,
) -> Response {
    match d.update_agent(&name, body.version).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    }
}

#[derive(serde::Deserialize)]
struct LogQuery {
    tail: Option<usize>,
    /// command, file, network, secret, blocked or warning.
    #[serde(rename = "type")]
    category: Option<String>,
}

async fn log(
    State(d): State<AppState>,
    UrlPath(id): UrlPath<String>,
    axum::extract::Query(q): axum::extract::Query<LogQuery>,
) -> Response {
    if d.status(&id).await.is_none() {
        return err(StatusCode::NOT_FOUND, format!("no session '{id}'"));
    }
    match d.log(&id, q.tail.unwrap_or(50).min(10_000), q.category.as_deref()) {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    }
}

async fn attach(
    State(d): State<AppState>,
    UrlPath(id): UrlPath<String>,
    body: axum::body::Bytes,
) -> Response {
    if d.status(&id).await.is_none() {
        return err(StatusCode::NOT_FOUND, format!("no session '{id}'"));
    }
    let files = match crate::attach::check(&body) {
        Ok(f) => f,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("{e:#}")),
    };
    drop(body);
    match d.attach_files(&id, files).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

async fn previews(State(d): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    if d.status(&id).await.is_none() {
        return err(StatusCode::NOT_FOUND, format!("no session '{id}'"));
    }
    match d.list_previews(&id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

async fn set_preview(
    State(d): State<AppState>,
    UrlPath((id, port)): UrlPath<(String, u16)>,
    Json(body): Json<fortling_api::PreviewSettings>,
) -> Response {
    if d.status(&id).await.is_none() {
        return err(StatusCode::NOT_FOUND, format!("no session '{id}'"));
    }
    match d.set_preview(&id, port, body.rewrite_host).await {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => err(
            StatusCode::NOT_FOUND,
            format!("port {port} is not a preview of {id}"),
        ),
        Err(e) => err(StatusCode::CONFLICT, format!("{e:#}")),
    }
}

async fn exec_ws(
    State(d): State<AppState>,
    UrlPath(id): UrlPath<String>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = run_exec(d, id, socket).await {
            tracing::debug!("exec ended with error: {e:#}");
        }
    })
}

async fn run_exec(d: Arc<Daemon>, id: String, socket: WebSocket) -> Result<()> {
    let (mut tx, mut rx) = socket.split();
    let send_msg =
        |m: exec::ServerMsg| Message::Text(serde_json::to_string(&m).expect("serializes").into());

    let start: exec::Start = match rx.next().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str(&t).context("bad exec start message")?,
        _ => bail!("expected an exec start message"),
    };
    let session = match d.exec(&id, start).await {
        Ok(s) => s,
        Err(e) => {
            tx.send(send_msg(exec::ServerMsg::Error(format!("{e:#}"))))
                .await?;
            return Ok(());
        }
    };
    let fortling_driver::ExecSession {
        mut stdin,
        mut output,
        control,
    } = session;

    // Client → process: stdin, resize, EOF.
    let ctl = control.clone();
    let input = tokio::spawn(async move {
        while let Some(Ok(msg)) = rx.next().await {
            match msg {
                Message::Binary(b) => {
                    if stdin.write_all(&b).await.is_err() {
                        break;
                    }
                    let _ = stdin.flush().await;
                }
                Message::Text(t) => match serde_json::from_str::<exec::ClientMsg>(&t) {
                    Ok(exec::ClientMsg::Resize(size)) => {
                        let _ = ctl.resize(size).await;
                    }
                    Ok(exec::ClientMsg::Eof) => {
                        let _ = stdin.shutdown().await;
                    }
                    Err(_) => {}
                },
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    // Process → client: output, then the exit code.
    while let Some(chunk) = output.next().await {
        let (tag, data) = match chunk {
            Ok(ExecOutput::Stdout(b)) => (exec::STDOUT, b),
            Ok(ExecOutput::Stderr(b)) => (exec::STDERR, b),
            Err(e) => {
                tx.send(send_msg(exec::ServerMsg::Error(e.to_string())))
                    .await?;
                break;
            }
        };
        let mut frame = Vec::with_capacity(data.len() + 1);
        frame.push(tag);
        frame.extend_from_slice(&data);
        if tx.send(Message::Binary(frame.into())).await.is_err() {
            input.abort();
            return Ok(());
        }
    }
    input.abort();
    let code = control.exit_code().await.ok().flatten();
    tx.send(send_msg(exec::ServerMsg::Exit(code))).await?;
    let _ = tx.close().await;
    Ok(())
}

async fn agent_ws(
    State(d): State<AppState>,
    UrlPath(id): UrlPath<String>,
    ws: WebSocketUpgrade,
) -> Response {
    ws.on_upgrade(move |socket| async move {
        if let Err(e) = run_agent(d, id, socket).await {
            tracing::debug!("agent terminal connection ended: {e:#}");
        }
    })
}

fn agent_msg(m: &agent::ServerMsg) -> Message {
    Message::Text(serde_json::to_string(m).expect("serializes").into())
}

async fn run_agent(d: Arc<Daemon>, id: String, socket: WebSocket) -> Result<()> {
    use crate::terminal::Event;
    use tokio::sync::broadcast::error::RecvError;

    let (mut tx, mut rx) = socket.split();
    let attach: agent::Attach = match rx.next().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str(&t).context("bad attach message")?,
        _ => bail!("expected an attach message"),
    };
    let a = match d.attach_agent(&id, attach.size).await {
        Ok(a) => a,
        Err(e) => {
            tx.send(agent_msg(&agent::ServerMsg::Error(format!("{e:#}"))))
                .await?;
            let _ = tx.close().await;
            return Ok(());
        }
    };
    tx.send(agent_msg(&agent::ServerMsg::Attached(a.state)))
        .await?;
    tx.send(Message::Binary(a.scrollback.into())).await?;

    let term = a.term.clone();
    let (daemon, session) = (d.clone(), id.clone());
    let mut input = tokio::spawn(async move {
        while let Some(Ok(msg)) = rx.next().await {
            match msg {
                Message::Binary(b) => term.input(&b).await,
                Message::Text(t) => match serde_json::from_str::<agent::ClientMsg>(&t) {
                    Ok(agent::ClientMsg::Resize(size)) => term.resize(size).await,
                    Ok(agent::ClientMsg::Restart) => {
                        if let Err(e) = term.restart().await {
                            tracing::warn!("restarting the agent: {e:#}");
                            // Not `ServerMsg::Error`: the CLI exits on it.
                            let why = daemon.explain(&session, e).await;
                            term.note(&format!("could not restart the agent: {why:#}"))
                                .await;
                        }
                    }
                    Err(_) => {}
                },
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    let mut events = a.events;
    let result = loop {
        tokio::select! {
            ev = events.recv() => {
                let msg = match ev {
                    Ok(Event::Output(b)) => Message::Binary(b),
                    Ok(Event::Msg(m)) => agent_msg(&m),
                    Err(RecvError::Lagged(_)) => {
                        let _ = tx.send(agent_msg(&agent::ServerMsg::Error(
                            "terminal output fell behind; reattach to resync".into(),
                        ))).await;
                        break Ok(());
                    }
                    Err(RecvError::Closed) => break Ok(()),
                };
                if tx.send(msg).await.is_err() {
                    break Ok(());
                }
            }
            // The client went away.
            _ = &mut input => break Ok(()),
        }
    };
    input.abort();
    let _ = tx.close().await;
    result
}

/// The bound API socket. Holds the lock that keeps a second daemon off it.
pub struct Bound {
    listener: UnixListener,
    _lock: std::fs::File,
}

/// How long a new daemon waits for one that is shutting down.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Lock `<socket>.lock` for this process's lifetime. Clients start the daemon
/// on demand, so two may start at once; without the lock the second could
/// mistake the first's new socket for a stale one and replace it.
async fn lock(socket: &Path) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let mut path = socket.as_os_str().to_owned();
    path.push(".lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("opening {}", Path::new(&path).display()))?;
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        // SAFETY: the descriptor is open for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::WouldBlock {
            return Err(e).with_context(|| format!("locking {}", Path::new(&path).display()));
        }
        // Wait only for one that is exiting, not one that serves.
        if Instant::now() >= deadline || tokio::net::UnixStream::connect(socket).await.is_ok() {
            bail!(
                "a fortling daemon is already running for {}",
                socket.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Bind the API socket safely:
/// - the parent directory must be ours and not writable by others;
/// - a live daemon on the socket is an error; a stale socket file is replaced;
/// - the socket is mode 0600.
pub async fn bind(socket: &Path) -> Result<Bound> {
    let dir = socket.parent().context("socket path has no parent")?;
    if !dir.exists() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let meta = std::fs::metadata(dir)?;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    if meta.uid() != uid {
        bail!(
            "{} is not owned by you; refusing to put the fortling socket there",
            dir.display()
        );
    }
    if meta.mode() & 0o022 != 0 {
        bail!(
            "{} is writable by other users; refusing to put the fortling socket there",
            dir.display()
        );
    }
    let lock = lock(socket).await?;
    if socket.exists() {
        if tokio::net::UnixStream::connect(socket).await.is_ok() {
            bail!(
                "a fortling daemon is already listening on {}",
                socket.display()
            );
        }
        std::fs::remove_file(socket)?;
    }
    let listener =
        UnixListener::bind(socket).with_context(|| format!("binding {}", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(Bound {
        listener,
        _lock: lock,
    })
}

pub async fn serve(daemon: Arc<Daemon>, bound: Bound) -> Result<()> {
    let Bound { listener, _lock } = bound;
    axum::serve(listener, router(daemon)).await?;
    Ok(())
}
