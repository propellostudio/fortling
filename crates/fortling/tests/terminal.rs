//! The agent terminal over the real API socket, against the fake driver: lazy
//! start, shared attachments, replay, detach without stopping, exit and restart.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use common::*;
use fortling::client::Client;
use fortling::daemon::{Config, Daemon};
use fortling_api::agent::{self, AgentState, ServerMsg};
use fortling_api::{TermSize, UpRequest};
use fortling_driver::Registry;
use fortling_driver_fake::FakeDriver;
use fortling_secrets::MemoryStore;
use futures_util::{SinkExt, StreamExt};
use tokio::net::UnixStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

type Ws = WebSocketStream<UnixStream>;

fn spec(command: &str) -> String {
    format!(
        "version: 1\nruntime: {{ driver: fake }}\nagent: {{ name: test, command: {command}, env: {{ FOO: bar }} }}\n"
    )
}

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    client: Client,
    spec: PathBuf,
    id: String,
}

async fn env(yaml: &str) -> Env {
    let tmp = tempfile::Builder::new()
        .prefix("agt")
        .tempdir_in("/tmp")
        .unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, yaml);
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
    let socket = tmp.path().join("run/fortling.sock");
    let listener = fortling::server::bind(&socket).await.unwrap();
    tokio::spawn(fortling::server::serve(daemon.clone(), listener));
    let id = fortling_api::session_id(&spec);
    let e = Env {
        _tmp: tmp,
        fake,
        daemon,
        client: Client::new(socket),
        spec,
        id,
    };
    e.up().await;
    e
}

impl Env {
    async fn up(&self) {
        self.daemon
            .up(UpRequest {
                spec_path: self.spec.clone(),
                profile: None,
                approve: None,
            })
            .await
            .ok()
            .expect("up");
    }

    async fn attach(&self, size: Option<TermSize>) -> (Ws, AgentState) {
        let mut ws = self
            .client
            .websocket(&format!("/v1/sessions/{}/agent", self.id))
            .await
            .unwrap();
        send_json(&mut ws, &agent::Attach { size }).await;
        let state = match next_msg(&mut ws).await {
            Some(ServerMsg::Attached(s)) => s,
            other => panic!("expected attached, got {other:?}"),
        };
        (ws, state)
    }

    fn agent_execs(&self) -> usize {
        self.fake
            .exec_requests()
            .iter()
            .filter(|(_, r)| r.tty && r.workdir.as_deref() == Some("/workspace"))
            .count()
    }
}

async fn send_json(ws: &mut Ws, v: &impl serde::Serialize) {
    ws.send(Message::Text(serde_json::to_string(v).unwrap().into()))
        .await
        .unwrap();
}

/// Next text message, skipping output.
async fn next_msg(ws: &mut Ws) -> Option<ServerMsg> {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("timed out")?
            .ok()?
        {
            Message::Text(t) => return Some(serde_json::from_str(&t).unwrap()),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

/// Collect output until it contains `want`; returns everything read. Text
/// messages are collected too, as `<msg>` lines, so ordering can be checked.
async fn read_until(ws: &mut Ws, want: &str) -> String {
    let mut out = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !out.contains(want) {
        let msg = tokio::time::timeout_at(deadline, ws.next())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {want:?}; got {out:?}"));
        match msg {
            Some(Ok(Message::Binary(b))) => out.push_str(&String::from_utf8_lossy(&b)),
            Some(Ok(Message::Text(t))) => out.push_str(&format!("<{t}>")),
            Some(Ok(_)) => {}
            other => panic!("connection ended waiting for {want:?}: {other:?}; got {out:?}"),
        }
    }
    out
}

#[tokio::test]
async fn first_attach_starts_the_agent_in_the_workspace() {
    let e = env(&spec("[cat]")).await;
    assert_eq!(e.agent_execs(), 0, "nothing runs before someone attaches");
    let (mut ws, state) = e
        .attach(Some(TermSize {
            cols: 120,
            rows: 40,
        }))
        .await;
    assert!(state.running);
    assert_eq!(state.command, ["cat"]);

    let reqs = e.fake.exec_requests();
    let (name, req) = reqs.last().unwrap();
    assert_eq!(name, &e.id);
    assert!(req.tty && req.stdin);
    assert_eq!(
        req.size,
        Some(TermSize {
            cols: 120,
            rows: 40
        })
    );
    assert_eq!(req.workdir.as_deref(), Some("/workspace"));
    assert_eq!(req.env.get("FOO").map(String::as_str), Some("bar"));
    assert_eq!(
        req.env.get("TERM").map(String::as_str),
        Some("xterm-256color")
    );
    assert_eq!(req.cmd, fortling::terminal::wrapped(&["cat".into()]));

    ws.send(Message::Binary(b"hello agent\n".to_vec().into()))
        .await
        .unwrap();
    read_until(&mut ws, "hello agent").await;
}

#[tokio::test]
async fn clients_share_one_agent_and_late_ones_get_the_replay() {
    let e = env(&spec("[cat]")).await;
    let (mut a, _) = e.attach(None).await;
    a.send(Message::Binary(b"before b\n".to_vec().into()))
        .await
        .unwrap();
    read_until(&mut a, "before b").await;

    let (mut b, state) = e.attach(None).await;
    assert!(state.running);
    read_until(&mut b, "before b").await; // replay
    assert_eq!(
        e.agent_execs(),
        1,
        "the second client did not start another agent"
    );

    b.send(Message::Binary(b"from b\n".to_vec().into()))
        .await
        .unwrap();
    read_until(&mut a, "from b").await;
    read_until(&mut b, "from b").await;

    // Detaching does not stop the agent.
    a.close(None).await.unwrap();
    drop(a);
    tokio::time::sleep(Duration::from_millis(100)).await;
    b.send(Message::Binary(b"still here\n".to_vec().into()))
        .await
        .unwrap();
    read_until(&mut b, "still here").await;
    drop(b);
    let (mut c, state) = e.attach(None).await;
    assert!(state.running);
    let replay = read_until(&mut c, "still here").await;
    assert!(replay.contains("before b") && replay.contains("from b"));
    assert_eq!(e.agent_execs(), 1);
}

#[tokio::test]
async fn an_exited_agent_stays_exited_until_restarted() {
    let e = env(&spec("[echo, bye]")).await;
    let (mut ws, _) = e.attach(None).await;
    let out = read_until(&mut ws, r#"{"exited":{"code":0}}"#).await;
    assert!(out.contains("bye"), "{out}");
    assert!(out.contains("[agent exited with code 0]"), "{out}");

    // A new client sees it exited, with the replay; it does not restart it.
    let (mut late, state) = e.attach(None).await;
    assert!(!state.running);
    assert_eq!(state.exit_code, Some(0));
    read_until(&mut late, "[agent exited with code 0]").await;
    assert_eq!(e.agent_execs(), 1);

    // Input to an exited agent goes nowhere; restart starts it again.
    late.send(Message::Binary(b"ignored\n".to_vec().into()))
        .await
        .unwrap();
    send_json(&mut late, &agent::ClientMsg::Restart).await;
    let out = read_until(&mut ws, r#""exited""#).await;
    assert!(out.contains(r#"{"started":"#), "{out}");
    assert!(out.contains("[restarting the agent]"), "{out}");
    assert_eq!(e.agent_execs(), 2);
}

#[tokio::test]
async fn restart_is_ignored_while_running() {
    let e = env(&spec("[cat]")).await;
    let (mut ws, _) = e.attach(None).await;
    send_json(&mut ws, &agent::ClientMsg::Restart).await;
    ws.send(Message::Binary(b"ping\n".to_vec().into()))
        .await
        .unwrap();
    read_until(&mut ws, "ping").await;
    assert_eq!(e.agent_execs(), 1);
}

#[tokio::test]
async fn attaching_to_an_unknown_or_stopped_session_fails_cleanly() {
    let e = env(&spec("[cat]")).await;
    let mut ws = e
        .client
        .websocket("/v1/sessions/fortling-nope-00000000/agent")
        .await
        .unwrap();
    send_json(&mut ws, &agent::Attach { size: None }).await;
    match next_msg(&mut ws).await {
        Some(ServerMsg::Error(m)) => assert!(m.contains("no session"), "{m}"),
        other => panic!("{other:?}"),
    }

    e.daemon.stop(&e.id).await.unwrap();
    let mut ws = e
        .client
        .websocket(&format!("/v1/sessions/{}/agent", e.id))
        .await
        .unwrap();
    send_json(&mut ws, &agent::Attach { size: None }).await;
    match next_msg(&mut ws).await {
        Some(ServerMsg::Error(m)) => assert!(m.contains("not running"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn restarting_without_a_sandbox_says_what_to_do() {
    let e = env(&spec("[cat]")).await;
    let (mut ws, _) = e.attach(None).await;
    e.daemon.stop(&e.id).await.unwrap();
    read_until(&mut ws, r#"{"exited":{"code":null}}"#).await;

    send_json(&mut ws, &agent::ClientMsg::Restart).await;
    read_until(
        &mut ws,
        "could not restart the agent: The sandbox is not running",
    )
    .await;

    // The connection stays, and gets the agent once the sandbox is back.
    e.up().await;
    read_until(&mut ws, r#"{"started":"#).await;
}

#[tokio::test]
async fn an_expired_sandbox_says_its_time_limit() {
    let e = env(&spec("[cat]")).await;
    let (mut ws, _) = e.attach(None).await;
    let long_ago = SystemTime::now() - Duration::from_secs(48 * 3600);
    e.fake.set_started_at(&e.id, long_ago);
    e.daemon.tick().await;
    read_until(&mut ws, r#"{"exited":{"code":null}}"#).await;

    send_json(&mut ws, &agent::ClientMsg::Restart).await;
    read_until(&mut ws, "time limit. Click Restart").await;

    e.up().await;
    read_until(&mut ws, r#"{"started":"#).await;
}

#[tokio::test]
async fn the_agent_starts_again_with_the_sandbox() {
    let e = env(&spec("[cat]")).await;
    let (mut ws, _) = e.attach(None).await;

    // Stop takes the agent with it; a client still attached is told.
    e.daemon.stop(&e.id).await.unwrap();
    let out = read_until(&mut ws, r#"{"exited":{"code":null}}"#).await;
    assert!(out.contains("[agent stopped with the sandbox]"), "{out}");

    // Start: the attached client gets a new agent without asking.
    e.up().await;
    read_until(&mut ws, r#"{"started":"#).await;
    assert_eq!(e.agent_execs(), 2);

    // With nobody attached, the next attach starts it.
    ws.close(None).await.unwrap();
    drop(ws);
    tokio::time::sleep(Duration::from_millis(100)).await;
    e.daemon.stop(&e.id).await.unwrap();
    e.up().await;
    assert_eq!(e.agent_execs(), 2);
    let (_ws, state) = e.attach(None).await;
    assert!(state.running);
    assert_eq!(e.agent_execs(), 3);
}

#[tokio::test]
async fn an_agent_that_exited_by_itself_starts_again_after_stop_and_start() {
    let e = env(&spec("[echo, bye]")).await;
    let (mut ws, _) = e.attach(None).await;
    read_until(&mut ws, r#"{"exited":{"code":0}}"#).await;
    drop(ws);
    // `up` of a running sandbox leaves it exited.
    e.up().await;
    let (ws, state) = e.attach(None).await;
    assert!(!state.running);
    drop(ws);
    // Let the server notice the client left: an attached one would be resumed.
    tokio::time::sleep(Duration::from_millis(100)).await;
    e.daemon.stop(&e.id).await.unwrap();
    e.up().await;
    let (_ws, state) = e.attach(None).await;
    assert!(state.running);
    assert_eq!(e.agent_execs(), 2);
}

#[tokio::test]
async fn down_forgets_the_agent() {
    let e = env(&spec("[cat]")).await;
    let (ws, _) = e.attach(None).await;
    drop(ws);
    e.daemon.down(&e.id).await.unwrap();
    e.up().await;
    let (_ws, state) = e.attach(None).await;
    assert!(state.running);
    assert_eq!(e.agent_execs(), 2, "a fresh session starts a fresh agent");
}
