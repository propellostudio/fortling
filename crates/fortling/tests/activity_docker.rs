//! M6 acceptance against Docker (runc and gVisor), through the real CLI and
//! daemon: after a session runs a command, the log shows each category
//! (the `fortling exec`, the shell command noted inside the sandbox, the file it
//! wrote, a blocked and an allowed request), and `fortling allow` makes the
//! one-line agent.yaml change that `up` then applies.
//!
//! Needs a Docker engine with internet access (it installs the Claude Code
//! layer from npm) and the helper image (scripts/build-images.sh).
//! `FORTLING_REQUIRE_DOCKER=1` turns a skip into a failure.

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use common::*;
use serde_json::Value;

fn ready() -> bool {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED M6 activity suite: no Docker engine ({e})");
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
        eprintln!("SKIPPED M6 activity suite: {image} missing");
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

fn spec(isolation: &str) -> String {
    format!(
        "version: 1
agent: {{ name: claude-code, command: [sh] }}
runtime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}
network:
  egress:
    allow:
      - registry.npmjs.org
"
    )
}

fn log(d: &Daemon, repo: &std::path::Path) -> Vec<Value> {
    d.ok(&["logs", "--json", "-n", "500"], repo)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn session(isolation: &str) {
    let d = start_daemon_with(&[("FORTLING_ACTIVITY_MS", "300")]);
    let repo = d.home.join(format!("src/activity-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(&repo, &spec(isolation));
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(&["up", "--yes"], &repo);
    // Nothing serves yet: Docker's DNS listener (127.0.0.11, on networks with
    // egress) is not a preview.
    let previews: Vec<Value> = serde_json::from_str(&d.ok(&["previews", "--json"], &repo)).unwrap();
    assert!(previews.is_empty(), "{previews:?}");

    let script = "cd /workspace && echo hi > made-in-sandbox.txt \
        && (curl -s -m 5 -o /dev/null https://example.com || true) \
        && curl -s -m 20 -o /dev/null -w '%{http_code}' https://registry.npmjs.org/";
    let out = d.ok(&["exec", "-T", "--", "bash", "-c", script], &repo);
    assert_eq!(out.trim(), "200", "registry reachable through the proxy");
    assert_eq!(
        std::fs::read_to_string(repo.join("made-in-sandbox.txt")).unwrap(),
        "hi\n"
    );

    let want = |e: &[Value]| {
        let has = |f: &dyn Fn(&Value) -> bool| e.iter().any(f);
        let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
        [
            has(&|v| {
                v["kind"] == "command" && v["via"] == "exec" && s(v, "cmd").starts_with("bash -c")
            }),
            has(&|v| {
                v["kind"] == "command"
                    && v["source"] == "sandbox"
                    && s(v, "cmd").contains("made-in-sandbox.txt")
            }),
            has(&|v| v["kind"] == "file" && s(v, "path") == "made-in-sandbox.txt"),
            has(&|v| {
                v["allowed"] == false
                    && (s(v, "name") == "example.com" || s(v, "host") == "example.com")
            }),
            has(&|v| {
                v["allowed"] == true
                    && (s(v, "host") == "registry.npmjs.org"
                        || s(v, "name") == "registry.npmjs.org")
            }),
        ]
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut entries = log(&d, &repo);
    while want(&entries).contains(&false) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(300));
        entries = log(&d, &repo);
    }
    let got = want(&entries);
    assert!(
        !got.contains(&false),
        "[exec, shell, file, blocked, allowed] = {got:?}\n{}",
        entries
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
    // The text view names the rule for the blocked request.
    let text = d.ok(&["logs", "--type", "blocked"], &repo);
    assert!(
        text.contains("BLOCKED") && text.contains("example.com"),
        "{text}"
    );

    // "Allow this host": one line added, applied by `up` after approval.
    let before = std::fs::read_to_string(repo.join("agent.yaml")).unwrap();
    let out = d.ok(&["allow", "example.com", "--yes"], &repo);
    assert!(out.contains("+      - example.com"), "{out}");
    let after = std::fs::read_to_string(repo.join("agent.yaml")).unwrap();
    assert_eq!(
        after,
        before.replace(
            "      - registry.npmjs.org\n",
            "      - registry.npmjs.org\n      - example.com\n"
        )
    );
    let up = d.cli(&["up"], &repo);
    assert!(!up.status.success(), "widening needs approval");
    assert!(
        String::from_utf8_lossy(&up.stderr).contains("network.egress.allow: + example.com"),
        "{}",
        String::from_utf8_lossy(&up.stderr)
    );
    d.ok(&["up", "--yes"], &repo);
    let out = d.ok(
        &[
            "exec",
            "-T",
            "--",
            "sh",
            "-c",
            "curl -s -m 20 -o /dev/null -w '%{http_code}' https://example.com/",
        ],
        &repo,
    );
    assert_eq!(out.trim(), "200", "example.com allowed after approval");
}

#[test]
fn activity_runc() {
    if ready() {
        session("container");
    }
}

#[test]
fn activity_gvisor() {
    if ready() && has_runsc() {
        session("gvisor");
    }
}
