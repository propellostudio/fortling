//! M4 acceptance against Docker (runc and gVisor), through the real daemon: a
//! dev server the agent starts inside the sandbox, bound to its loopback only,
//! is listed without configuration and served at
//! `http://<session>-<port>.localhost:<preview port>/`, WebSockets included.
//!
//! Needs a Docker engine and the agentd images (scripts/build-images.sh);
//! `AGENTD_REQUIRE_DOCKER=1` turns a skip into a failure.

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use agentd::client::Client;
use agentd_api::agent::{self, ServerMsg};
use agentd_api::{Preview, TermSize, Version};
use common::*;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;

/// A dev server with no dependencies: HTTP on 127.0.0.1:5173 (loopback only)
/// and 0.0.0.0:3000, and a minimal WebSocket endpoint that greets and echoes.
const SERVER_JS: &str = r#"
const http = require("http"), crypto = require("crypto");
function app(req, res) {
  if (req.url === "/redirect") { res.writeHead(302, { Location: "http://localhost:5173/next" }); return res.end(); }
  res.end("host=" + req.headers.host + " path=" + req.url);
}
function ws(req, sock) {
  const accept = crypto.createHash("sha1").update(req.headers["sec-websocket-key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest("base64");
  sock.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n");
  const frame = (s) => { const b = Buffer.from(s); return Buffer.concat([Buffer.from([0x81, b.length]), b]); };
  sock.write(frame("hello " + req.headers.host));
  sock.on("data", (d) => {
    if ((d[0] & 0x0f) !== 1) return sock.end();
    const len = d[1] & 0x7f, mask = d.subarray(2, 6), p = Buffer.alloc(len);
    for (let i = 0; i < len; i++) p[i] = d[6 + i] ^ mask[i % 4];
    sock.write(frame("echo:" + p.toString()));
  });
}
for (const [port, host] of [[5173, "127.0.0.1"], [3000, "0.0.0.0"]]) {
  const s = http.createServer(app); s.on("upgrade", ws); s.listen(port, host);
}
console.log("dev servers up");
"#;

fn ready() -> bool {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED M4 preview suite: no Docker engine ({e})");
        return false;
    }
    let version = env!("CARGO_PKG_VERSION");
    for image in [
        format!("agentd-node-24:{version}"),
        format!("agentd-proxy:{version}"),
    ] {
        let ok = Command::new("docker")
            .args(["image", "inspect", &image])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            assert!(
                std::env::var("AGENTD_REQUIRE_DOCKER").as_deref() != Ok("1"),
                "AGENTD_REQUIRE_DOCKER=1 but {image} is missing: run scripts/build-images.sh"
            );
            eprintln!("SKIPPED M4 preview suite: {image} missing");
            return false;
        }
    }
    true
}

fn has_runsc() -> bool {
    let out = Command::new("docker")
        .args(["info", "--format", "{{json .Runtimes}}"])
        .output()
        .unwrap();
    let ok = String::from_utf8_lossy(&out.stdout).contains("runsc");
    if !ok {
        assert!(
            !require_gvisor(),
            "AGENTD_REQUIRE_GVISOR=1 but the engine has no runsc"
        );
        eprintln!("SKIPPED gVisor tier: no runsc");
    }
    ok
}

fn run(f: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

async fn http_get(preview_port: u16, host: &str, path: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", preview_port))
        .await
        .unwrap();
    s.write_all(
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
    )
    .await
    .unwrap();
    let mut out = String::new();
    tokio::time::timeout(Duration::from_secs(20), s.read_to_string(&mut out))
        .await
        .expect("response in time")
        .unwrap();
    out
}

async fn previews_session(isolation: &str) {
    let d = start_daemon();
    let repo = d.home.join(format!("src/preview-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(
        &repo,
        &format!(
            "version: 1\nagent: {{ name: dev, command: [node, server.js] }}\nruntime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}\n"
        ),
    );
    std::fs::write(repo.join("server.js"), SERVER_JS).unwrap();
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(&["up", "--yes"], &repo);
    let id = d.status(&repo).id;
    let c = Client::new(&d.socket);
    let v: Version = c
        .expect::<(), _>(agentd::client::Method::GET, "/v1/version", None)
        .await
        .unwrap();
    let pp = v.preview_port.expect("preview server running");

    // Nothing listening yet: no previews.
    let none: Vec<Preview> = serde_json::from_str(&d.ok(&["previews", "--json"], &repo)).unwrap();
    assert!(none.is_empty(), "{none:?}");

    // Start the "agent" (the dev server).
    let mut ws = c
        .websocket(&format!("/v1/sessions/{id}/agent"))
        .await
        .unwrap();
    ws.send(Message::Text(
        serde_json::to_string(&agent::Attach {
            size: Some(TermSize { cols: 80, rows: 24 }),
        })
        .unwrap()
        .into(),
    ))
    .await
    .unwrap();
    match ws.next().await {
        Some(Ok(Message::Text(t))) => assert!(matches!(
            serde_json::from_str(&t).unwrap(),
            ServerMsg::Attached(_)
        )),
        other => panic!("expected attached, got {other:?}"),
    }

    // Detected without configuration.
    let deadline = Instant::now() + Duration::from_secs(60);
    let list = loop {
        let list: Vec<Preview> =
            serde_json::from_str(&d.ok(&["previews", "--json"], &repo)).unwrap();
        if list.len() >= 2 {
            break list;
        }
        assert!(
            Instant::now() < deadline,
            "dev servers not detected: {list:?}"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let p5173 = list.iter().find(|p| p.port == 5173).expect("5173 listed");
    let p3000 = list.iter().find(|p| p.port == 3000).expect("3000 listed");
    assert!(p5173.loopback_only && !p3000.loopback_only);
    assert!(p5173.rewrite_host);
    let host = format!("{id}-5173.localhost:{pp}");
    assert_eq!(p5173.url, format!("http://{host}/"));

    // HTTP to a loopback-only server, with host rewrite.
    let r = http_get(pp, &host, "/hello").await;
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert!(r.ends_with("host=localhost:5173 path=/hello"), "{r}");
    let r = http_get(pp, &host, "/redirect").await;
    assert!(r.contains(&format!("location: http://{host}/next")), "{r}");

    // Host rewrite off for 3000 only.
    d.ok(&["previews"], &repo);
    let _: Preview = c
        .expect(
            agentd::client::Method::POST,
            &format!("/v1/sessions/{id}/previews/3000"),
            Some(&agentd_api::PreviewSettings {
                rewrite_host: false,
            }),
        )
        .await
        .unwrap();
    let host3000 = format!("{id}-3000.localhost:{pp}");
    let r = http_get(pp, &host3000, "/").await;
    assert!(r.ends_with(&format!("host={host3000} path=/")), "{r}");

    // WebSockets (HMR).
    let stream = TcpStream::connect(("127.0.0.1", pp)).await.unwrap();
    let (mut hmr, resp) = tokio_tungstenite::client_async(format!("ws://{host}/ws"), stream)
        .await
        .unwrap();
    assert_eq!(resp.status(), 101);
    let hello = tokio::time::timeout(Duration::from_secs(20), hmr.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(hello, Message::Text("hello localhost:5173".into()));
    hmr.send(Message::Text("update".into())).await.unwrap();
    let echo = tokio::time::timeout(Duration::from_secs(20), hmr.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(echo, Message::Text("echo:update".into()));

    // Foreign hosts and ports nobody listens on are refused.
    assert!(
        http_get(pp, &format!("evil.example:{pp}"), "/")
            .await
            .starts_with("HTTP/1.1 404")
    );
    assert!(
        http_get(pp, &format!("{id}-9999.localhost:{pp}"), "/")
            .await
            .starts_with("HTTP/1.1 502")
    );

    // The relay is root's: the agent cannot replace it.
    let out = Command::new("docker")
        .args(["exec", &id, "sh", "-c", "stat -c '%u %a' /opt/agentd/agentd-relay; touch /opt/agentd/agentd-relay 2>&1 || echo denied"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(out.starts_with("0 755"), "{out}");
    assert!(out.contains("denied"), "{out}");
}

#[test]
fn previews_runc() {
    if ready() {
        run(previews_session("container"));
    }
}

#[test]
fn previews_gvisor() {
    if ready() && has_runsc() {
        run(previews_session("gvisor"));
    }
}
