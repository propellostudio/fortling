//! `fortling send` through the real CLI, socket and daemon (D74): the fake
//! driver keeps the archive the sandbox would unpack.

mod common;

use std::path::PathBuf;

use common::*;

const SPEC: &str = "version: 1\nruntime: { driver: fake }\nagent: { name: test, command: [cat] }\n";

/// A daemon, a repo that is up, and a folder outside it.
fn setup() -> (Daemon, PathBuf, PathBuf) {
    let d = start_daemon_with(&[]);
    let repo = d.home.join("repo");
    let outside = d.home.join("outside");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    write_repo(&repo, SPEC);
    d.ok(&["up", "--yes"], &repo);
    (d, repo, outside)
}

#[test]
fn send_copies_outside_files_and_points_at_workspace_ones() {
    let (d, repo, outside) = setup();
    std::fs::write(repo.join("notes.md"), "n").unwrap();
    // Larger than axum's default body limit and any pipe buffer.
    std::fs::write(outside.join("my shot.png"), vec![7u8; 5 << 20]).unwrap();
    let shot = outside.join("my shot.png");
    let out = d.ok(&["send", shot.to_str().unwrap(), "notes.md"], &repo);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(lines[0].starts_with("/tmp/fortling-attachments/"), "{out}");
    assert!(lines[0].ends_with("/my_shot.png"), "{out}");
    assert!(!out.contains("outside"), "no host path: {out}");
    assert_eq!(lines[1], "/workspace/notes.md");

    let log = d.ok(&["logs", "--json", "--type", "file"], &repo);
    let entries: Vec<serde_json::Value> = log
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|e: &serde_json::Value| e["kind"] == "attach")
        .collect();
    assert_eq!(entries.len(), 1, "only the copied file: {log}");
    assert_eq!(entries[0]["path"], lines[0]);
    assert_eq!(entries[0]["bytes"], 5 << 20);
    let text = d.ok(&["logs", "--type", "file"], &repo);
    assert!(
        text.contains("attach  /tmp/fortling-attachments/"),
        "{text}"
    );
}

#[test]
fn send_asks_before_credentials() {
    let (d, repo, outside) = setup();
    std::fs::write(outside.join("id_ed25519"), "k").unwrap();
    std::os::unix::fs::symlink(outside.join("id_ed25519"), outside.join("notes.txt")).unwrap();
    for name in ["id_ed25519", "notes.txt"] {
        let p = outside.join(name);
        let out = d.cli(&["send", p.to_str().unwrap()], &repo);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success());
        assert!(err.contains("may hold credentials"), "{err}");
        let out = d.ok(&["send", "--yes", p.to_str().unwrap()], &repo);
        assert!(out.trim().ends_with(name), "{out}");
    }
}

#[test]
fn send_copies_folders_and_says_what_it_left_out() {
    let (d, repo, outside) = setup();
    let dir = outside.join("my designs");
    std::fs::create_dir_all(dir.join("node_modules")).unwrap();
    std::fs::create_dir_all(dir.join("v2")).unwrap();
    std::fs::write(dir.join("v2/a b.txt"), "a").unwrap();
    std::fs::create_dir_all(repo.join("src")).unwrap();
    let out = d.cli(&["send", dir.to_str().unwrap(), "src"], &repo);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(out.status.success(), "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(lines[0].ends_with("/my_designs"), "{stdout}");
    assert_eq!(lines[1], "/workspace/src");
    assert!(
        stderr.contains("my designs: left out node_modules"),
        "{stderr}"
    );
    assert!(stderr.contains("is a copy"), "{stderr}");

    std::fs::write(dir.join("v2/.env"), "k").unwrap();
    let out = d.cli(&["send", dir.to_str().unwrap()], &repo);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("my designs/v2/.env may hold"), "{err}");
}

#[test]
fn send_needs_a_running_sandbox() {
    let (d, repo, outside) = setup();
    d.ok(&["stop"], &repo);
    std::fs::write(outside.join("a.txt"), "a").unwrap();
    let out = d.cli(&["send", outside.join("a.txt").to_str().unwrap()], &repo);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("The sandbox is not running. Click Start"),
        "{err}"
    );
}
