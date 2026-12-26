//! `fortling send` against Docker (runc and gVisor; D74): the file arrives
//! intact and private in the sandbox's /tmp, not in the repo, and stopping the
//! sandbox clears it. Needs a Docker engine and scripts/build-images.sh.
//! `FORTLING_REQUIRE_DOCKER=1` turns a skip into a failure.

mod common;

use std::process::Command;

use common::*;

fn session(isolation: &str) {
    let d = start_daemon_with(&[]);
    let repo = d.home.join(format!("src/attach-{isolation}"));
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(
        &repo,
        &format!(
            "version: 1\nagent: {{ name: test, command: [sh] }}\nruntime: {{ driver: docker, isolation: {isolation}, image: base/node-24 }}\n"
        ),
    );
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    d.ok(&["up", "--yes"], &repo);

    let data: Vec<u8> = (0..20u32 << 20).map(|i| ((i * 31) >> 3) as u8).collect();
    let shot = d.home.join("my shot.png");
    std::fs::write(&shot, &data).unwrap();
    let small = d.home.join("a.txt");
    std::fs::write(&small, "hello\n").unwrap();
    let out = d.ok(
        &["send", shot.to_str().unwrap(), small.to_str().unwrap()],
        &repo,
    );
    let at: Vec<&str> = out.lines().collect();
    let exec = |cmd: &[&str]| {
        let mut args = vec!["exec", "-T", "--no-stdin", "--"];
        args.extend(cmd);
        d.ok(&args, &repo)
    };
    assert_eq!(exec(&["cat", at[1]]), "hello\n");
    assert_eq!(exec(&["stat", "-c", "%a", at[1]]).trim(), "600");
    let want = Command::new("sha256sum").arg(&shot).output().unwrap();
    let want = String::from_utf8(want.stdout).unwrap();
    let got = exec(&["sha256sum", at[0]]);
    assert_eq!(got.split(' ').next(), want.split(' ').next());
    // A folder keeps its structure and names, empty folders included.
    let dir = d.home.join("designs");
    let long = format!("v2/{}", "long name ".repeat(15));
    std::fs::create_dir_all(dir.join(&long)).unwrap();
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    std::fs::write(dir.join(&long).join("ü.txt"), "deep\n").unwrap();
    let out = d.ok(&["send", dir.to_str().unwrap()], &repo);
    let at = out.trim();
    assert_eq!(exec(&["cat", &format!("{at}/{long}/ü.txt")]), "deep\n");
    assert_eq!(exec(&["ls", "-A", at]), "empty\nv2\n");
    // Nothing staged is left, and nothing is in the repo.
    let left = exec(&["ls", "-A", "/tmp/fortling-attachments"]);
    assert_eq!(left.lines().count(), 2, "{left}");
    assert!(!repo.join("a.txt").exists());

    d.ok(&["stop"], &repo);
    d.ok(&["up", "--yes"], &repo);
    let tmp = exec(&["ls", "-A", "/tmp"]);
    assert!(!tmp.contains("fortling-attachments"), "{tmp}");
}

#[test]
fn send_reaches_the_sandbox() {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED attachments suite: no Docker engine ({e})");
        return;
    }
    session("container");
    let info = Command::new("docker")
        .args(["info", "--format", "{{json .Runtimes}}"])
        .output()
        .unwrap();
    if String::from_utf8_lossy(&info.stdout).contains("runsc") {
        session("gvisor");
    } else {
        assert!(!require_gvisor(), "the engine has no runsc");
        eprintln!("SKIPPED gVisor tier: no runsc");
    }
}
