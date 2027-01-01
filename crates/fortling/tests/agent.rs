//! M3 acceptance against Docker, through the real daemon and its agent terminal
//! API (what the desktop app uses):
//! - the agent runs in a PTY in /workspace: `stty size` follows resizes;
//! - files it writes in /workspace appear on the host, owned by you;
//! - detaching leaves it running, and reattaching replays its output;
//! - Claude Code starts from base/node-24 plus its agent layer (both built by
//!   the daemon on first use; needs network on the Docker host).
//!
//! Needs a Docker engine and the helper image (scripts/build-images.sh);
//! `FORTLING_REQUIRE_DOCKER=1` turns a skip into a failure.

mod common;

use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::time::Duration;

use common::*;
use fortling::client::Client;
use fortling_api::agent::{self, AgentState, ServerMsg};
use fortling_api::{AgentCli, TermSize};
use futures_util::{SinkExt, StreamExt};
use tokio::net::UnixStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

type Ws = WebSocketStream<UnixStream>;

fn spec(isolation: &str, command: &str) -> String {
    format!(
        "version: 1\nagent: {{ name: test, command: {command} }}\nruntime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}\n"
    )
}

async fn attach(d: &Daemon, id: &str, size: TermSize) -> (Ws, AgentState) {
    let mut ws = Client::new(&d.socket)
        .websocket(&format!("/v1/sessions/{id}/agent"))
        .await
        .unwrap();
    send_json(&mut ws, &agent::Attach { size: Some(size) }).await;
    match ws.next().await {
        Some(Ok(Message::Text(t))) => match serde_json::from_str(&t).unwrap() {
            ServerMsg::Attached(s) => (ws, s),
            other => panic!("expected attached, got {other:?}"),
        },
        other => panic!("expected attached, got {other:?}"),
    }
}

async fn send_json(ws: &mut Ws, v: &impl serde::Serialize) {
    ws.send(Message::Text(serde_json::to_string(v).unwrap().into()))
        .await
        .unwrap();
}

async fn type_in(ws: &mut Ws, s: &str) {
    ws.send(Message::Binary(s.as_bytes().to_vec().into()))
        .await
        .unwrap();
}

/// Terminal output with escape sequences removed.
fn plain(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.peek() == Some(&'\\')) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Read until the (escape-stripped) output contains `want`. Text messages are
/// included as `<json>`.
async fn read_until(ws: &mut Ws, want: &str, secs: u64) -> String {
    let mut raw = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !plain(&raw).contains(want) {
        let msg = match tokio::time::timeout_at(deadline, ws.next()).await {
            Ok(m) => m,
            Err(_) => panic!("timed out waiting for {want:?}; got:\n{}", plain(&raw)),
        };
        match msg {
            Some(Ok(Message::Binary(b))) => raw.push_str(&String::from_utf8_lossy(&b)),
            Some(Ok(Message::Text(t))) => raw.push_str(&format!("<{t}>")),
            Some(Ok(_)) => {}
            other => panic!(
                "connection ended waiting for {want:?}: {other:?}; got:\n{}",
                plain(&raw)
            ),
        }
    }
    plain(&raw)
}

fn images_ready() -> bool {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED M3 agent suite: no Docker engine ({e})");
        return false;
    }
    let image = format!("fortling-proxy:{}", env!("CARGO_PKG_VERSION"));
    let ok = Command::new("docker")
        .args(["image", "inspect", &image])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        assert!(
            std::env::var("FORTLING_REQUIRE_DOCKER").as_deref() != Ok("1"),
            "FORTLING_REQUIRE_DOCKER=1 but {image} is missing: run scripts/build-images.sh"
        );
        eprintln!("SKIPPED M3 agent suite: {image} missing");
    }
    ok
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
            "FORTLING_REQUIRE_GVISOR=1 but the engine has no runsc"
        );
        eprintln!("SKIPPED gVisor tier: no runsc");
    }
    ok
}

async fn shell_session(isolation: &str) {
    let d = start_daemon();
    let repo = d.home.join(format!("src/term-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(&repo, &spec(isolation, "[sh]"));
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(&["up", "--yes"], &repo);
    let id = d.status(&repo).id;

    let (mut ws, state) = attach(
        &d,
        &id,
        TermSize {
            cols: 120,
            rows: 40,
        },
    )
    .await;
    assert!(state.running, "{state:?}");
    assert_eq!(state.command, ["sh"]);

    // A real PTY that follows resizes, in /workspace.
    type_in(&mut ws, "stty size; pwd\n").await;
    // Both lines can arrive in one chunk: read once, up to the later one.
    let out = read_until(&mut ws, "/workspace", 20).await;
    assert!(out.contains("40 120"), "{out}");
    send_json(
        &mut ws,
        &agent::ClientMsg::Resize(TermSize {
            cols: 100,
            rows: 30,
        }),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    type_in(&mut ws, "stty size\n").await;
    read_until(&mut ws, "30 100", 10).await;

    // What the agent writes in /workspace appears on the host, owned by us.
    type_in(
        &mut ws,
        "echo from-the-agent > agent-was-here.txt; echo done-$((40+2))\n",
    )
    .await;
    read_until(&mut ws, "done-42", 10).await;
    let file = repo.join("agent-was-here.txt");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap().trim(),
        "from-the-agent"
    );
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    assert_eq!(std::fs::metadata(&file).unwrap().uid(), uid);

    // Detach: the agent keeps running; reattaching replays its output.
    ws.close(None).await.unwrap();
    drop(ws);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (mut ws, state) = attach(
        &d,
        &id,
        TermSize {
            cols: 100,
            rows: 30,
        },
    )
    .await;
    assert!(state.running, "detaching stopped the agent: {state:?}");
    read_until(&mut ws, "done-42", 10).await;
    type_in(&mut ws, "echo still-$((1+1))-alive\n").await;
    read_until(&mut ws, "still-2-alive", 10).await;

    // Exit and restart.
    type_in(&mut ws, "exit 3\n").await;
    read_until(&mut ws, r#"{"exited":{"code":3}}"#, 10).await;
    send_json(&mut ws, &agent::ClientMsg::Restart).await;
    read_until(&mut ws, r#"{"started":"#, 10).await;
    type_in(&mut ws, "echo back-$((2+2))\n").await;
    read_until(&mut ws, "back-4", 10).await;
    drop(ws);
    d.ok(&["down"], &repo);
}

async fn claude_starts(isolation: &str) {
    let d = start_daemon();
    let repo = d.home.join(format!("src/claude-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    // The standard preset's agent: claude.
    write_repo(
        &repo,
        &format!(
            "version: 1\nruntime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}\n"
        ),
    );
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(&["up", "--yes"], &repo);
    let id = d.status(&repo).id;
    let (mut ws, state) = attach(
        &d,
        &id,
        TermSize {
            cols: 120,
            rows: 40,
        },
    )
    .await;
    assert_eq!(state.command, ["claude"]);
    assert!(state.running, "{state:?}");
    // No network in this sandbox: Claude Code draws its banner, then reports it
    // cannot reach api.anthropic.com (which is why `fortling init` allows it).
    // Claude Code positions text with cursor moves, so compare without spaces.
    let out = read_until(&mut ws, "Anthropic", 90).await;
    let squashed: String = out.split_whitespace().collect();
    assert!(
        squashed.contains("ClaudeCode") || squashed.contains("UnabletoconnecttoAnthropic"),
        "{out}"
    );
    assert!(!out.contains("not found"), "{out}");
    drop(ws);
    d.ok(&["down"], &repo);
}

/// An image outside the catalog gets the agent's CLI added, and an
/// `agent.command` it still lacks is reported.
fn own_image_is_checked() {
    let d = start_daemon();
    let repo = d.home.join("src/own-image");
    std::fs::create_dir_all(&repo).unwrap();
    for (command, missing) in [("codex", false), ("no-such-command", true)] {
        write_repo(
            &repo,
            &format!(
                "version: 1\nagent: {{ name: codex, command: [{command}] }}\nruntime: {{ driver: docker, isolation: container, image: 'node:24-bookworm-slim' }}\n"
            ),
        );
        let _cleanup = DownOnDrop {
            d: &d,
            repo: repo.clone(),
        };
        d.ok(&["up", "--yes"], &repo);
        let s = d.status(&repo);
        assert_eq!(s.agent_cli, Some(AgentCli::Installed), "{:?}", s.warnings);
        assert!(s.agent_version.is_some());
        assert_eq!(
            s.warnings.iter().any(|w| w.contains("was not found")),
            missing,
            "{command}: {:?}",
            s.warnings
        );
    }
}

/// The note is mounted inside the home volume, and the folder made for it stays
/// the agent's to write in, on a new volume and on a kept one.
fn home_stays_writable(isolation: &str, agent: &str, check: &str) {
    let d = start_daemon();
    let repo = d.home.join(format!("src/{agent}-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(
        &repo,
        &format!(
            "version: 1\nagent: {{ name: {agent}, command: [sh] }}\nruntime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}\n"
        ),
    );
    let rules = d.home.join("rules.md");
    std::fs::write(&rules, "rule-from-the-user\n").unwrap();
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(
        &[
            "files",
            "add",
            rules.to_str().unwrap(),
            "--instructions",
            "--yes",
        ],
        &repo,
    );
    for _ in 0..2 {
        d.ok(&["up", "--yes"], &repo);
        d.ok(&["exec", "--", "sh", "-c", check], &repo);
        d.ok(&["down"], &repo);
    }
}

fn notes_leave_the_home_writable(isolation: &str) {
    const CODEX: &str = r#"set -e
        grep -q rule-from-the-user ~/.codex/AGENTS.md
        grep -q 'Working in fortling' ~/.codex/AGENTS.md
        if (echo x >> ~/.codex/AGENTS.md) 2>/dev/null; then exit 1; fi
        test "$(stat -c %u ~/.codex)" = "$(id -u)"
        touch ~/.codex/written
        test -r /usr/share/fortling/agent.schema.json"#;
    // Gemini's own file stays writable and imports the note once.
    const GEMINI: &str = r#"set -e
        grep -q rule-from-the-user ~/.gemini/fortling.md
        if (echo x >> ~/.gemini/fortling.md) 2>/dev/null; then exit 1; fi
        test "$(grep -cxF '@./fortling.md' ~/.gemini/GEMINI.md)" = 1
        echo remembered >> ~/.gemini/GEMINI.md"#;
    home_stays_writable(isolation, "codex", CODEX);
    home_stays_writable(isolation, "gemini-cli", GEMINI);
}

fn run(f: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

#[test]
fn m3_agent_terminal_container() {
    if images_ready() {
        run(async {
            shell_session("container").await;
            claude_starts("container").await;
        });
        notes_leave_the_home_writable("container");
    }
}

#[test]
fn agent_cli_in_an_image_outside_the_catalog() {
    if images_ready() {
        own_image_is_checked();
    }
}

#[test]
fn m3_agent_terminal_gvisor() {
    if images_ready() && has_runsc() {
        run(async {
            shell_session("gvisor").await;
            claude_starts("gvisor").await;
        });
        notes_leave_the_home_writable("gvisor");
    }
}
