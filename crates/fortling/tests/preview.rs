//! Previews end to end against the fake driver: a real HTTP/WebSocket server
//! stands in for a dev server inside the sandbox.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as AxMessage, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;
use bytes::Bytes;
use common::*;
use fortling::daemon::{Config, Daemon};
use fortling_api::UpRequest;
use fortling_driver::{ListeningPort, Registry};
use fortling_driver_fake::{Call, FakeDriver};
use fortling_secrets::MemoryStore;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

/// A stand-in dev server: reports the headers it got, redirects, echoes WS.
async fn dev_server() -> SocketAddr {
    async fn show(h: HeaderMap) -> String {
        let get = |k: &str| {
            h.get(k)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .to_string()
        };
        format!(
            "host={} origin={} referer={}",
            get("host"),
            get("origin"),
            get("referer")
        )
    }
    async fn ws(up: WebSocketUpgrade) -> impl IntoResponse {
        up.on_upgrade(|mut s| async move {
            let _ = s
                .send(AxMessage::Text("hello-from-dev-server".into()))
                .await;
            while let Some(Ok(AxMessage::Text(t))) = s.recv().await {
                let _ = s.send(AxMessage::Text(format!("echo:{t}").into())).await;
            }
        })
    }
    let app = axum::Router::new()
        .route("/", get(show))
        .route(
            "/login",
            get(|| async { Redirect::temporary("http://localhost:5173/next") }),
        )
        .route("/ws", get(ws));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    addr
}

struct Env {
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    id: String,
    preview: SocketAddr,
}

async fn env(preview_yaml: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(
        &repo,
        &format!("version: 1\nruntime: {{ driver: fake }}\n{preview_yaml}"),
    );
    let fake = Arc::new(FakeDriver::default());
    let mut reg = Registry::new();
    reg.register(fake.clone());
    let daemon = Daemon::new(
        Config {
            state_dir: tmp.path().join("state"),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: "fortling-proxy:test".into(),
            helper: None,
            secrets: Arc::new(MemoryStore::default()),
            test_upstream_roots_pem: None,
            catalog_keys: vec![],
            activity_poll: Duration::from_secs(3600),
        },
        reg,
    )
    .unwrap();
    daemon
        .up(UpRequest {
            spec_path: spec.clone(),
            profile: None,
            approve: None,
        })
        .await
        .ok()
        .expect("up");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let preview = l.local_addr().unwrap();
    daemon.previews().set_port(preview.port());
    tokio::spawn(fortling::preview::serve(daemon.clone(), l));
    let id = fortling_api::session_id(&spec);
    Env {
        repo: repo.canonicalize().unwrap(),
        _tmp: tmp,
        fake,
        daemon,
        id,
        preview,
    }
}

impl Env {
    async fn serve_dev(&self, port: u16, loopback_only: bool) {
        let addr = dev_server().await;
        self.fake.route_port(&self.id, port, addr);
        self.fake.set_listening(
            &self.id,
            vec![ListeningPort {
                port,
                loopback_only,
            }],
        );
    }

    fn host(&self, port: u16) -> String {
        format!("{}-{port}.localhost:{}", self.id, self.preview.port())
    }

    fn connects(&self) -> usize {
        self.fake
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::ConnectPort(..)))
            .count()
    }
}

type Sender = hyper::client::conn::http1::SendRequest<Empty<Bytes>>;

async fn browser(addr: SocketAddr) -> Sender {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    sender
}

async fn get_on(
    s: &mut Sender,
    host: &str,
    path: &str,
    origin: Option<&str>,
) -> (u16, HeaderMap, String) {
    let mut req = Request::get(path).header("host", host);
    if let Some(o) = origin {
        req = req
            .header("origin", o)
            .header("referer", format!("{o}/page"));
    }
    s.ready().await.unwrap();
    let res = s
        .send_request(req.body(Empty::new()).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn listed_and_served_with_host_rewrite_on_one_connection() {
    let e = env("").await;
    e.serve_dev(5173, true).await;
    let list = e.daemon.list_previews(&e.id).await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].url, format!("http://{}/", e.host(5173)));
    assert!(list[0].rewrite_host && list[0].loopback_only);

    let origin = format!("http://{}", e.host(5173));
    let mut b = browser(e.preview).await;
    let (status, _, body) = get_on(&mut b, &e.host(5173), "/", Some(&origin)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        "host=localhost:5173 origin=http://localhost:5173 referer=http://localhost:5173/page"
    );
    // Keep-alive: the second request reuses the connection into the sandbox.
    let (status, headers, _) = get_on(&mut b, &e.host(5173), "/login", None).await;
    assert_eq!(status, 307);
    assert_eq!(headers["location"], format!("{origin}/next"));
    assert_eq!(e.connects(), 1);
}

#[tokio::test]
async fn host_rewrite_can_be_switched_off_per_preview() {
    let e = env("").await;
    e.serve_dev(3000, false).await;
    let p = e
        .daemon
        .set_preview(&e.id, 3000, false)
        .await
        .unwrap()
        .unwrap();
    assert!(!p.rewrite_host);
    let mut b = browser(e.preview).await;
    let (_, _, body) = get_on(&mut b, &e.host(3000), "/", None).await;
    assert_eq!(body, format!("host={} origin=- referer=-", e.host(3000)));
    let (_, headers, _) = get_on(&mut b, &e.host(3000), "/login", None).await;
    assert_eq!(
        headers["location"], "http://localhost:5173/next",
        "no mapping when off"
    );
}

#[tokio::test]
async fn websockets_pass_through() {
    let e = env("").await;
    e.serve_dev(5173, true).await;
    let stream = TcpStream::connect(e.preview).await.unwrap();
    let (mut ws, resp) =
        tokio_tungstenite::client_async(format!("ws://{}/ws", e.host(5173)), stream)
            .await
            .unwrap();
    assert_eq!(resp.status(), 101);
    let first = ws.next().await.unwrap().unwrap();
    assert_eq!(first, Message::Text("hello-from-dev-server".into()));
    ws.send(Message::Text("hmr-update".into())).await.unwrap();
    let echo = ws.next().await.unwrap().unwrap();
    assert_eq!(echo, Message::Text("echo:hmr-update".into()));
}

#[tokio::test]
async fn previews_say_when_the_page_is_stale() {
    let e = env("").await;
    e.serve_dev(5173, true).await;
    let get = || async { e.daemon.list_previews(&e.id).await.unwrap()[0].clone() };
    let first = get().await;
    assert_eq!((first.revision, first.live_reload), (0, false));

    std::fs::write(e.repo.join("index.html"), "<h1>hi</h1>").unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while get().await.revision == first.revision {
        assert!(tokio::time::Instant::now() < deadline, "no new revision");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // An open WebSocket: the page reloads itself.
    let stream = TcpStream::connect(e.preview).await.unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(format!("ws://{}/ws", e.host(5173)), stream)
        .await
        .unwrap();
    ws.next().await.unwrap().unwrap();
    assert!(get().await.live_reload);

    // A server that went away and came back is a new one.
    let before = get().await.revision;
    e.fake.set_listening(&e.id, vec![]);
    tokio::time::sleep(Duration::from_millis(1100)).await; // past the scan cache
    assert!(e.daemon.list_previews(&e.id).await.unwrap().is_empty());
    e.serve_dev(5173, true).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(get().await.revision > before);
}

#[tokio::test]
async fn only_preview_hosts_and_listening_ports_are_served() {
    let e = env("").await;
    e.serve_dev(5173, true).await;
    let mut b = browser(e.preview).await;
    // Wrong host (e.g. DNS rebinding to 127.0.0.1): 404, nothing touched.
    let (status, _, _) = get_on(
        &mut b,
        &format!("evil.example:{}", e.preview.port()),
        "/",
        None,
    )
    .await;
    assert_eq!(status, 404);
    let (status, _, _) = get_on(
        &mut b,
        &format!("fortling-nope-00000000-5173.localhost:{}", e.preview.port()),
        "/",
        None,
    )
    .await;
    assert_eq!(status, 502);
    // Not listening: refused before connecting into the sandbox.
    let (status, _, body) = get_on(&mut b, &e.host(8080), "/", None).await;
    assert_eq!(status, 502);
    assert!(body.contains("not a preview"), "{body}");
    assert_eq!(e.connects(), 0);
}

#[tokio::test]
async fn an_explicit_port_list_limits_previews() {
    let e = env("preview: { ports: [3000] }\n").await;
    e.serve_dev(5173, true).await; // listening, but not listed
    assert!(e.daemon.list_previews(&e.id).await.unwrap().is_empty());
    let mut b = browser(e.preview).await;
    let (status, _, _) = get_on(&mut b, &e.host(5173), "/", None).await;
    assert_eq!(status, 502);

    let e = env("preview: { ports: [] }\n").await;
    e.serve_dev(5173, true).await;
    assert!(e.daemon.list_previews(&e.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn previews_need_a_running_sandbox() {
    let e = env("").await;
    e.serve_dev(5173, true).await;
    e.daemon.stop(&e.id).await.unwrap();
    // The scan is cached for a second; wait it out.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let mut b = browser(e.preview).await;
    let (status, _, _) = get_on(&mut b, &e.host(5173), "/", None).await;
    assert_eq!(status, 502);
    let err = e.daemon.list_previews(&e.id).await.unwrap_err();
    let err = format!("{err:#}");
    assert!(
        err.contains("The sandbox is not running. Click Start"),
        "{err}"
    );
}
