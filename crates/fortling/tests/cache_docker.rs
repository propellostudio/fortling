//! M5 acceptance against Docker (runc and gVisor), through the real CLI and
//! daemon: a second `npm install` in a fresh sandbox of the same repo is faster
//! than the first (per-repo cache volume), the agent's home survives the
//! sandbox, and `fortling down --purge` removes both volumes.
//!
//! Needs a Docker engine with internet access (it builds base/node-24 and
//! installs from registry.npmjs.org) and the helper image
//! (scripts/build-images.sh). `FORTLING_REQUIRE_DOCKER=1` turns a skip into a
//! failure.

mod common;

use std::process::Command;
use std::time::{Duration, Instant};

use common::*;

fn ready() -> bool {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED M5 cache suite: no Docker engine ({e})");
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
        eprintln!("SKIPPED M5 cache suite: {image} missing");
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

/// Tarballs worth caching (~30 MB), pinned.
const PACKAGE_JSON: &str = r#"{
  "name": "cache-check",
  "private": true,
  "dependencies": { "typescript": "5.6.3", "rxjs": "7.8.1", "lodash": "4.17.21", "date-fns": "4.1.0" }
}
"#;

fn timed_install(d: &Daemon, repo: &std::path::Path) -> Duration {
    let t = Instant::now();
    d.ok(
        &[
            "exec",
            "--",
            "npm",
            "install",
            "--no-audit",
            "--no-fund",
            "--loglevel=error",
        ],
        repo,
    );
    t.elapsed()
}

fn volumes(id: &str) -> Vec<String> {
    let out = Command::new("docker")
        .args([
            "volume",
            "ls",
            "-q",
            "--filter",
            &format!("label=dev.fortling.session={id}"),
        ])
        .output()
        .unwrap();
    let mut v: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(String::from)
        .collect();
    v.sort();
    v
}

fn second_install_is_faster(isolation: &str) {
    let d = start_daemon();
    let repo = d.home.join(format!("src/cache-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(
        &repo,
        &format!(
            "version: 1\nagent: {{ name: custom, command: [sh] }}\nruntime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}\nnetwork:\n  egress:\n    allow: [registry.npmjs.org]\n"
        ),
    );
    std::fs::write(repo.join("package.json"), PACKAGE_JSON).unwrap();
    let cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(&["up", "--yes"], &repo);
    let id = d.status(&repo).id;

    // Home and cache are writable by the agent.
    let out = d.ok(
        &[
            "exec",
            "--",
            "sh",
            "-c",
            "echo kept > ~/.marker && touch /var/cache/fortling/w && id -u",
        ],
        &repo,
    );
    assert_eq!(out.trim(), unsafe { libc::getuid() }.to_string());

    let cold = timed_install(&d, &repo);
    let cached = d.ok(
        &[
            "exec",
            "--",
            "sh",
            "-c",
            "ls /var/cache/fortling/npm/_cacache | head -1",
        ],
        &repo,
    );
    assert!(!cached.trim().is_empty(), "npm cache is empty");

    // A fresh sandbox for the same repo, without the installed packages.
    d.ok(&["down"], &repo);
    assert_eq!(volumes(&id), [format!("{id}-cache"), format!("{id}-home")]);
    std::fs::remove_dir_all(repo.join("node_modules")).unwrap();
    d.ok(&["up", "--yes"], &repo);
    assert_eq!(
        d.ok(&["exec", "--", "cat", "/home/agent/.marker"], &repo)
            .trim(),
        "kept"
    );
    let warm = timed_install(&d, &repo);
    eprintln!("npm install ({isolation}): cold {cold:?}, warm {warm:?}");
    assert!(
        warm < cold.mul_f64(0.8),
        "second install not measurably faster: cold {cold:?}, warm {warm:?}"
    );

    // --purge removes the volumes.
    let out = d.ok(&["down", "--purge"], &repo);
    assert!(out.contains("removed volume"), "{out}");
    assert!(volumes(&id).is_empty(), "{:?}", volumes(&id));
    std::mem::forget(cleanup);
}

#[test]
fn cache_runc() {
    if ready() {
        second_install_is_faster("container");
    }
}

#[test]
fn cache_gvisor() {
    if ready() && has_runsc() {
        second_install_is_faster("gvisor");
    }
}
