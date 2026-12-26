//! Previews: dev servers in sandboxes, served on 127.0.0.1 at
//! `http://<session>-<port>.localhost:<preview port>/`.
//!
//! - Ports come from the sandbox's `/proc/net/tcp*` (`preview.ports: auto`) or
//!   the spec's list, refreshed at most once a second while someone asks.
//! - Each browser connection gets one connection into the sandbox (the driver's
//!   `connect_port`: an in-sandbox relay), reused for its keep-alive requests.
//! - Routing is by `Host` only. Anything else (including DNS-rebinding attempts,
//!   whose Host is the attacker's name) gets 404.
//! - With host rewrite on (the default), the server sees `Host: localhost:<port>`
//!   and a matching `Origin`/`Referer`, as if opened directly; redirects back to
//!   `localhost:<port>` are mapped to the preview URL. It can be switched off per
//!   preview for apps that need their real origin.
//! - WebSocket upgrades are passed through (hot module reload).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use fortling_api::Preview;
use fortling_driver::{ListeningPort, SandboxDriver};
use fortling_spec::model::{PreviewPort, PreviewPorts};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::header::{HOST, HeaderValue, LOCATION, ORIGIN, REFERER};
use hyper::{HeaderMap, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;

use crate::daemon::Daemon;

/// How long a port scan stays fresh.
const SCAN_TTL: Duration = Duration::from_secs(1);

pub const DEFAULT_PORT: u16 = 7770;

/// Split `<session>-<port>.localhost[:<preview port>]` (case-insensitive).
pub fn parse_host(host: &str, preview_port: u16) -> Option<(String, u16)> {
    let host = host.to_ascii_lowercase();
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) => (n, p.parse::<u16>().ok()?),
        None => (host.as_str(), 80),
    };
    if port != preview_port {
        return None;
    }
    let label = name.strip_suffix(".localhost")?;
    if label.is_empty() || label.contains('.') || label.len() > 63 {
        return None;
    }
    let (session, sandbox_port) = label.rsplit_once('-')?;
    if session.is_empty()
        || !session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return None;
    }
    let sandbox_port: u16 = sandbox_port.parse().ok().filter(|p| *p > 0)?;
    Some((session.to_string(), sandbox_port))
}

pub fn origin(session: &str, port: u16, preview_port: u16) -> String {
    format!("http://{session}-{port}.localhost:{preview_port}")
}

/// Make a request look as if it was made to `localhost:<port>` directly.
pub fn rewrite_request(headers: &mut HeaderMap, preview_origin: &str, port: u16) {
    let local = format!("localhost:{port}");
    let local_origin = format!("http://{local}");
    headers.insert(
        HOST,
        HeaderValue::from_str(&local).expect("valid header value"),
    );
    if headers
        .get(ORIGIN)
        .is_some_and(|o| o.as_bytes() == preview_origin.as_bytes())
    {
        headers.insert(
            ORIGIN,
            HeaderValue::from_str(&local_origin).expect("valid header value"),
        );
    }
    if let Some(r) = headers.get(REFERER).and_then(|r| r.to_str().ok())
        && let Some(rest) = r.strip_prefix(preview_origin)
        && let Ok(v) = HeaderValue::from_str(&format!("{local_origin}{rest}"))
    {
        headers.insert(REFERER, v);
    }
}

/// Map redirects to `localhost:<port>` (or 127.0.0.1 / [::1]) back to the preview.
pub fn rewrite_response(headers: &mut HeaderMap, preview_origin: &str, port: u16) {
    let Some(loc) = headers.get(LOCATION).and_then(|l| l.to_str().ok()) else {
        return;
    };
    for local in [
        format!("http://localhost:{port}"),
        format!("http://127.0.0.1:{port}"),
        format!("http://[::1]:{port}"),
    ] {
        if let Some(rest) = loc.strip_prefix(&local)
            && (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?'))
        {
            if let Ok(v) = HeaderValue::from_str(&format!("{preview_origin}{rest}")) {
                headers.insert(LOCATION, v);
            }
            return;
        }
    }
}

/// Which listening ports are previews, per the spec.
pub fn select_ports(
    spec: &PreviewPorts,
    default_rewrite: bool,
    listening: &[ListeningPort],
) -> Vec<(ListeningPort, bool)> {
    match spec {
        PreviewPorts::Auto(_) => listening.iter().map(|l| (*l, default_rewrite)).collect(),
        PreviewPorts::List(list) => listening
            .iter()
            .filter_map(|l| {
                list.iter().find_map(|p| match p {
                    PreviewPort::Port(n) if *n == l.port => Some((*l, default_rewrite)),
                    PreviewPort::Detailed { port, rewrite_host } if *port == l.port => {
                        Some((*l, rewrite_host.unwrap_or(default_rewrite)))
                    }
                    _ => None,
                })
            })
            .collect(),
    }
}

/// Daemon-side preview state: recent scans and per-preview overrides.
#[derive(Default)]
pub struct Previews {
    scans: Mutex<HashMap<String, (Instant, Vec<ListeningPort>)>>,
    /// Host-rewrite toggles set from the app, per (session, port).
    overrides: Mutex<HashMap<(String, u16), bool>>,
    port: Mutex<Option<u16>>,
    servers: Mutex<HashMap<(String, u16), Server>>,
}

/// What is known about one dev server, to tell when its page is stale.
#[derive(Default, Clone, Copy)]
struct Server {
    gone: bool,
    returns: u64,
    sockets: usize,
}

impl Previews {
    pub fn port(&self) -> Option<u16> {
        *self.port.lock().unwrap()
    }

    pub fn set_port(&self, port: u16) {
        *self.port.lock().unwrap() = Some(port);
    }

    pub async fn listening(
        &self,
        session: &str,
        driver: &Arc<dyn SandboxDriver>,
    ) -> Result<Vec<ListeningPort>> {
        if let Some((at, ports)) = self.scans.lock().unwrap().get(session)
            && at.elapsed() < SCAN_TTL
        {
            return Ok(ports.clone());
        }
        let ports = driver.list_listening_ports(session).await?;
        self.scans
            .lock()
            .unwrap()
            .insert(session.to_string(), (Instant::now(), ports.clone()));
        Ok(ports)
    }

    pub fn rewrite_override(&self, session: &str, port: u16) -> Option<bool> {
        self.overrides
            .lock()
            .unwrap()
            .get(&(session.to_string(), port))
            .copied()
    }

    pub fn set_rewrite(&self, session: &str, port: u16, on: bool) {
        self.overrides
            .lock()
            .unwrap()
            .insert((session.to_string(), port), on);
    }

    /// Note which ports are served now: one that was gone and is back counts
    /// as a new server, whose page should be loaded again.
    pub fn observe(&self, session: &str, ports: &[u16]) {
        let mut servers = self.servers.lock().unwrap();
        for p in ports {
            servers.entry((session.to_string(), *p)).or_default();
        }
        for ((s, port), server) in servers.iter_mut() {
            if s != session {
                continue;
            }
            let here = ports.contains(port);
            if here && server.gone {
                server.returns += 1;
            }
            server.gone = !here;
        }
    }

    /// (times the server came back, whether a WebSocket to it is open)
    pub fn server_state(&self, session: &str, port: u16) -> (u64, bool) {
        let servers = self.servers.lock().unwrap();
        let s = servers.get(&(session.to_string(), port));
        s.map_or((0, false), |s| (s.returns, s.sockets > 0))
    }

    fn socket(&self, key: &(String, u16), open: bool) {
        let mut servers = self.servers.lock().unwrap();
        let s = servers.entry(key.clone()).or_default();
        s.sockets = if open {
            s.sockets + 1
        } else {
            s.sockets.saturating_sub(1)
        };
    }

    /// The sandbox stopped: its servers went with it.
    pub fn stopped(&self, session: &str) {
        self.scans.lock().unwrap().remove(session);
        self.observe(session, &[]);
    }

    pub fn forget(&self, session: &str) {
        self.servers
            .lock()
            .unwrap()
            .retain(|(s, _), _| s != session);
        self.scans.lock().unwrap().remove(session);
        self.overrides
            .lock()
            .unwrap()
            .retain(|(s, _), _| s != session);
    }
}

/// Build the API view of selected ports.
pub fn views(
    session: &str,
    preview_port: u16,
    selected: &[(ListeningPort, bool)],
    overrides: impl Fn(u16) -> Option<bool>,
    // (revision, live_reload) of a port.
    freshness: impl Fn(u16) -> (u64, bool),
) -> Vec<Preview> {
    selected
        .iter()
        .map(|(l, rewrite)| (l, rewrite, freshness(l.port)))
        .map(|(l, rewrite, (revision, live_reload))| Preview {
            revision,
            live_reload,
            port: l.port,
            url: format!("{}/", origin(session, l.port, preview_port)),
            rewrite_host: overrides(l.port).unwrap_or(*rewrite),
            loopback_only: l.loopback_only,
        })
        .collect()
}

type Body = BoxBody<Bytes, hyper::Error>;

fn text(status: StatusCode, msg: impl Into<String>) -> Response<Body> {
    let mut r = Response::new(
        Full::new(Bytes::from(msg.into()))
            .map_err(|never| match never {})
            .boxed(),
    );
    *r.status_mut() = status;
    r.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

/// The upstream connection of one browser connection.
struct Upstream {
    key: (String, u16),
    sender: hyper::client::conn::http1::SendRequest<Incoming>,
}

/// Serve previews until the listener fails.
pub async fn serve(daemon: Arc<Daemon>, listener: TcpListener) -> Result<()> {
    loop {
        let (stream, peer) = listener.accept().await?;
        let d = daemon.clone();
        tokio::spawn(async move {
            if let Err(e) = serve_conn(d, stream, peer).await {
                tracing::debug!(%peer, "preview connection: {e}");
            }
        });
    }
}

async fn serve_conn(
    d: Arc<Daemon>,
    stream: tokio::net::TcpStream,
    _peer: SocketAddr,
) -> Result<()> {
    let upstream: Arc<tokio::sync::Mutex<Option<Upstream>>> = Default::default();
    let svc = hyper::service::service_fn(move |req| {
        let d = d.clone();
        let upstream = upstream.clone();
        async move { Ok::<_, std::convert::Infallible>(handle(d, upstream, req).await) }
    });
    hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), svc)
        .with_upgrades()
        .await?;
    Ok(())
}

async fn handle(
    d: Arc<Daemon>,
    upstream: Arc<tokio::sync::Mutex<Option<Upstream>>>,
    mut req: Request<Incoming>,
) -> Response<Body> {
    let Some(preview_port) = d.previews().port() else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "fortling previews are not running\n",
        );
    };
    let host = req
        .headers()
        .get(HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
        .or_else(|| req.uri().authority().map(|a| a.to_string()))
        .unwrap_or_default();
    let Some((session, port)) = parse_host(&host, preview_port) else {
        return text(
            StatusCode::NOT_FOUND,
            "Not a fortling preview. Previews are at http://<session>-<port>.localhost:<port>/\n",
        );
    };
    let (driver, rewrite) = match d.preview_target(&session, port).await {
        Ok(t) => t,
        Err(e) => return text(StatusCode::BAD_GATEWAY, format!("{e:#}\n")),
    };
    let preview_origin = origin(&session, port, preview_port);
    if rewrite {
        rewrite_request(req.headers_mut(), &preview_origin, port);
    }
    let wants_upgrade = req.headers().contains_key(hyper::header::UPGRADE);
    let websocket = req
        .headers()
        .get(hyper::header::UPGRADE)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
    let downstream_upgrade = wants_upgrade.then(|| hyper::upgrade::on(&mut req));

    let key = (session.clone(), port);
    let mut guard = upstream.lock().await;
    let reusable = guard
        .as_ref()
        .is_some_and(|u| u.key == key && !u.sender.is_closed());
    if !reusable {
        *guard = None;
        match connect(&driver, &session, port).await {
            Ok(sender) => *guard = Some(Upstream { key, sender }),
            Err(e) => {
                return text(
                    StatusCode::BAD_GATEWAY,
                    format!("Nothing answered on port {port} in the sandbox: {e:#}\n"),
                );
            }
        }
    }
    let up = guard.as_mut().expect("connected above");
    if up.sender.ready().await.is_err() {
        *guard = None;
        return text(
            StatusCode::BAD_GATEWAY,
            format!("The server on port {port} closed the connection; reload to retry.\n"),
        );
    }
    let mut resp = match up.sender.send_request(req).await {
        Ok(r) => r,
        Err(e) => {
            *guard = None;
            return text(
                StatusCode::BAD_GATEWAY,
                format!("Request to port {port} failed: {e}\n"),
            );
        }
    };
    if resp.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(down) = downstream_upgrade
    {
        // The upstream connection now carries the upgraded protocol.
        *guard = None;
        let up_upgrade = hyper::upgrade::on(&mut resp);
        let daemon = d.clone();
        let socket = websocket.then(|| (session.clone(), port));
        tokio::spawn(async move {
            match tokio::try_join!(down, up_upgrade) {
                Ok((down, up)) => {
                    let mut down = TokioIo::new(down);
                    let mut up = TokioIo::new(up);
                    if let Some(key) = &socket {
                        daemon.previews().socket(key, true);
                    }
                    let _ = tokio::io::copy_bidirectional(&mut down, &mut up).await;
                    if let Some(key) = &socket {
                        daemon.previews().socket(key, false);
                    }
                }
                Err(e) => tracing::debug!("preview upgrade failed: {e}"),
            }
        });
        let (parts, _) = resp.into_parts();
        return Response::from_parts(
            parts,
            Full::new(Bytes::new()).map_err(|n| match n {}).boxed(),
        );
    }
    drop(guard);
    if rewrite {
        rewrite_response(resp.headers_mut(), &preview_origin, port);
    }
    resp.map(|b| b.boxed())
}

async fn connect(
    driver: &Arc<dyn SandboxDriver>,
    session: &str,
    port: u16,
) -> Result<hyper::client::conn::http1::SendRequest<Incoming>> {
    let conn = driver.connect_port(session, port).await?;
    let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(conn)).await?;
    tokio::spawn(async move {
        if let Err(e) = connection.with_upgrades().await {
            tracing::debug!("preview upstream connection: {e}");
        }
    });
    Ok(sender)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fortling_spec::model::AutoTag;

    #[test]
    fn hosts() {
        assert_eq!(
            parse_host("fortling-app-1a2b3c4d-5173.localhost:7770", 7770),
            Some(("fortling-app-1a2b3c4d".into(), 5173))
        );
        assert_eq!(
            parse_host("FORTLING-APP-1A2B3C4D-5173.LOCALHOST:7770", 7770),
            Some(("fortling-app-1a2b3c4d".into(), 5173))
        );
        for bad in [
            "fortling-app-1a2b3c4d-5173.localhost:7771", // other port
            "fortling-app-1a2b3c4d-5173.localhost",      // no port (80)
            "evil.com:7770",                             // DNS rebinding
            "localhost:7770",
            "a.fortling-app-5173.localhost:7770", // nested label
            "fortling-app-0.localhost:7770",
            "fortling-app-70000.localhost:7770",
            "fortling-app-x.localhost:7770",
            "-5173.localhost:7770",
            "fortling_app-5173.localhost:7770",
        ] {
            assert_eq!(parse_host(bad, 7770), None, "{bad}");
        }
    }

    #[test]
    fn request_rewrite() {
        let o = "http://s-5173.localhost:7770";
        let mut h = HeaderMap::new();
        h.insert(HOST, HeaderValue::from_static("s-5173.localhost:7770"));
        h.insert(
            ORIGIN,
            HeaderValue::from_static("http://s-5173.localhost:7770"),
        );
        h.insert(
            REFERER,
            HeaderValue::from_static("http://s-5173.localhost:7770/a?b"),
        );
        rewrite_request(&mut h, o, 5173);
        assert_eq!(h[HOST], "localhost:5173");
        assert_eq!(h[ORIGIN], "http://localhost:5173");
        assert_eq!(h[REFERER], "http://localhost:5173/a?b");

        // Foreign origins pass through untouched (the server decides on CORS).
        let mut h = HeaderMap::new();
        h.insert(ORIGIN, HeaderValue::from_static("https://evil.example"));
        rewrite_request(&mut h, o, 5173);
        assert_eq!(h[ORIGIN], "https://evil.example");
    }

    #[test]
    fn redirects_map_back() {
        let o = "http://s-3000.localhost:7770";
        for (from, to) in [
            (
                "http://localhost:3000/login",
                "http://s-3000.localhost:7770/login",
            ),
            ("http://127.0.0.1:3000", "http://s-3000.localhost:7770"),
            (
                "http://[::1]:3000/?x=1",
                "http://s-3000.localhost:7770/?x=1",
            ),
            ("http://localhost:30001/", "http://localhost:30001/"),
            ("https://example.com/", "https://example.com/"),
            ("/relative", "/relative"),
        ] {
            let mut h = HeaderMap::new();
            h.insert(LOCATION, HeaderValue::from_str(from).unwrap());
            rewrite_response(&mut h, o, 3000);
            assert_eq!(h[LOCATION], to, "{from}");
        }
    }

    #[test]
    fn port_selection() {
        let l = |port, loopback_only| ListeningPort {
            port,
            loopback_only,
        };
        let listening = [l(3000, false), l(5173, true), l(9229, true)];
        let auto = select_ports(&PreviewPorts::Auto(AutoTag::Auto), true, &listening);
        assert_eq!(auto.len(), 3);
        let list = PreviewPorts::List(vec![
            PreviewPort::Port(5173),
            PreviewPort::Detailed {
                port: 3000,
                rewrite_host: Some(false),
            },
            PreviewPort::Port(8080), // not listening: not shown
        ]);
        let sel = select_ports(&list, true, &listening);
        assert_eq!(sel, vec![(l(3000, false), false), (l(5173, true), true)]);
        let v = views(
            "s",
            7770,
            &sel,
            |p| (p == 5173).then_some(false),
            |_| (0, false),
        );
        assert_eq!(v[0].url, "http://s-3000.localhost:7770/");
        assert!(!v[1].rewrite_host, "override wins");
        assert!(v[1].loopback_only);
    }
}
