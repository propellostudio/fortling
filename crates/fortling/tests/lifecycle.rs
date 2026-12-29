//! M1 acceptance through the real CLI and daemon processes:
//! - `fortling up` starts a sandbox;
//! - `fortling exec -- ls /` shows no host paths beyond /workspace;
//! - editing `resources` and running `fortling up` again reconciles in place.
//!
//! Runs against the fake driver always, and against Docker when an engine is
//! reachable (DOCKER_HOST or the default socket); otherwise the Docker variant
//! prints why it skipped.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::*;

fn spec(driver: &str, cpus: u32, memory: &str) -> String {
    format!(
        "version: 1\nruntime:\n  driver: {driver}\n  image: base/node-24\n  resources: {{ cpus: {cpus}, memory: {memory} }}\n"
    )
}

fn acceptance(driver: &str) {
    let d = start_daemon();
    let repo = d.home.join("src/app");
    std::fs::create_dir_all(&repo).unwrap();
    let spec_path = write_repo(&repo, &spec(driver, 2, "2Gi"));
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };

    // fortling up starts a sandbox.
    let out = d.ok(&["up", "--yes"], &repo);
    assert!(out.contains("created sandbox"), "{out}");
    let s1 = d.status(&repo);
    assert_eq!(s1.phase, fortling_api::Phase::Running);
    assert_eq!(s1.cpus, 2.0);
    assert_eq!(s1.memory_bytes, 2 << 30);

    // fortling exec -- ls / shows no host paths beyond /workspace.
    // `-a` on a real runtime, to catch hidden entries; the fake only knows `ls /`.
    let ls_cmd: &[&str] = if driver == "fake" {
        &["exec", "--", "ls", "/"]
    } else {
        &["exec", "--", "ls", "-a", "/"]
    };
    let ls = d.ok(ls_cmd, &repo);
    for entry in ls.lines().filter(|e| *e != "." && *e != "..") {
        assert!(
            EXPECTED_ROOT.contains(&entry),
            "unexpected entry in /: {entry}\n{ls}"
        );
    }
    assert!(ls.lines().any(|e| e == "workspace"));
    let mountinfo = d.ok(&["exec", "--", "cat", "/proc/self/mountinfo"], &repo);
    let bad = host_mounts_outside_workspace(&mountinfo);
    assert!(
        bad.is_empty(),
        "host mounts outside /workspace:\n{}",
        bad.join("\n")
    );
    if driver != "fake" {
        assert_session_volumes(&d.status(&repo).id);
    }

    // The repo is really there (fake: the mount exists in its spec).
    if driver != "fake" {
        assert_eq!(
            d.ok(&["exec", "--", "cat", "/workspace/README.md"], &repo),
            "hello\n"
        );
        // Runs as the host user, never root; agent.yaml is read-only.
        let id = d.ok(&["exec", "--", "id", "-u"], &repo);
        assert_ne!(id.trim(), "0");
        let w = d.cli(
            &["exec", "--", "sh", "-c", "echo x >> /workspace/agent.yaml"],
            &repo,
        );
        assert!(
            !w.status.success(),
            "agent.yaml must be read-only in the sandbox"
        );
        let w = d.cli(
            &[
                "exec",
                "--",
                "sh",
                "-c",
                "echo x > /workspace/.git/hooks/pre-commit",
            ],
            &repo,
        );
        assert!(
            !w.status.success(),
            ".git/hooks must be read-only in the sandbox"
        );
        // Workspace writes land on the host.
        d.ok(
            &[
                "exec",
                "--",
                "sh",
                "-c",
                "echo from-sandbox > /workspace/out.txt",
            ],
            &repo,
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("out.txt")).unwrap(),
            "from-sandbox\n"
        );
        // No network.
        let net = d.cli(
            &[
                "exec",
                "--",
                "sh",
                "-c",
                "cat /sys/class/net/*/operstate 2>/dev/null; ls /sys/class/net",
            ],
            &repo,
        );
        let ifaces = String::from_utf8_lossy(&net.stdout);
        assert!(
            ifaces.lines().all(|l| l == "lo" || l == "unknown"),
            "interfaces: {ifaces}"
        );
    }

    // An exec must exit when the command does, even if stdin stays open
    // (regression: the CLI used to wait forever on the stdin reader).
    let mut held = Command::new(env!("CARGO_BIN_EXE_fortling"))
        .args(["exec", "--", "echo", "done"])
        .current_dir(&repo)
        .env("FORTLING_SOCKET", &d.socket)
        .env("HOME", &d.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let _stdin_kept_open = held.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = held.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() > deadline {
            let _ = held.kill();
            panic!("fortling exec did not exit while its stdin was still open");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Exit codes and stdin pass through.
    let f = d.cli(&["exec", "--", "false"], &repo);
    assert_eq!(f.status.code(), Some(1));
    let cat = d.cli_stdin(&["exec", "--", "cat"], &repo, Some(b"piped input"));
    assert_eq!(String::from_utf8_lossy(&cat.stdout), "piped input");

    // Editing resources and running up again reconciles the change in place.
    std::fs::write(&spec_path, spec(driver, 3, "3Gi")).unwrap();
    // The daemon's file watcher may apply the edit before `up` does, which
    // then has nothing left to do. The result is checked either way.
    let out = d.ok(&["up"], &repo);
    assert!(
        out.contains("updated resources in place: cpus 2 → 3, memory 2Gi → 3Gi")
            || out.contains("no changes"),
        "{out}"
    );
    let s2 = d.status(&repo);
    assert_eq!(s2.cpus, 3.0);
    assert_eq!(s2.memory_bytes, 3 << 30);
    assert_eq!(
        s2.sandbox_id, s1.sandbox_id,
        "updated in place, not recreated"
    );

    // Running up again with no edits is a no-op.
    assert!(d.ok(&["up"], &repo).contains("no changes"));

    // Widening needs approval; without a terminal and without --yes, up refuses.
    std::fs::write(
        &spec_path,
        spec(driver, 3, "3Gi") + "network: { egress: { allow: [example.com] } }\n",
    )
    .unwrap();
    let refused = d.cli(&["up"], &repo);
    assert!(!refused.status.success());
    let err = String::from_utf8_lossy(&refused.stderr);
    assert!(
        err.contains("WIDENS") && err.contains("+ example.com"),
        "{err}"
    );

    // Down removes it.
    d.ok(&["down"], &repo);
    assert!(d.ok(&["status"], &repo).contains("no session"));
}

#[test]
fn m1_acceptance_fake_driver() {
    acceptance("fake");
}

#[test]
fn m1_acceptance_docker() {
    if let Err(e) = docker_available() {
        eprintln!(
            "SKIPPED m1_acceptance_docker: no Docker engine ({e}). Set DOCKER_HOST to run it."
        );
        return;
    }
    acceptance("docker");
}

#[test]
fn gvisor_tier_docker() {
    if let Err(e) = docker_available() {
        eprintln!("SKIPPED gvisor_tier_docker: no Docker engine ({e})");
        return;
    }
    let caps = tokio::runtime::Runtime::new().unwrap().block_on(async {
        use fortling_driver::SandboxDriver;
        fortling_driver_docker::DockerDriver::connect()
            .unwrap()
            .capabilities()
            .await
            .unwrap()
    });
    let d = start_daemon();
    let repo = d.home.join("src/strict");
    std::fs::create_dir_all(&repo).unwrap();
    write_repo(
        &repo,
        "version: 1\npreset: strict\nruntime: { driver: docker }\n",
    );
    let _cleanup = DownOnDrop {
        d: &d,
        repo: repo.clone(),
    };
    if !caps.isolation.contains(&fortling_driver::Isolation::Gvisor) {
        assert!(
            !require_gvisor(),
            "FORTLING_REQUIRE_GVISOR=1 but the engine has no runsc runtime"
        );
        // macOS cannot have runsc: run as a container, and say so (D25).
        if cfg!(target_os = "macos") {
            let out = d.cli(&["up", "--yes"], &repo);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{err}");
            assert!(err.contains("gVisor is not available on macOS"), "{err}");
            assert_eq!(d.status(&repo).isolation, "container");
            eprintln!("SKIPPED gvisor run: no gVisor on macOS (fallback verified)");
            return;
        }
        // Linux without runsc: refuse rather than silently degrade.
        let out = d.cli(&["up", "--yes"], &repo);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("runsc"));
        eprintln!("SKIPPED gvisor run: engine has no runsc runtime (refusal path verified)");
        return;
    }
    d.ok(&["up", "--yes"], &repo);
    assert_eq!(d.status(&repo).isolation, "gvisor");
    // gVisor runs its own kernel: the sandbox must not see the host's. (dmesg
    // would say "Starting gVisor", but the sandbox has no CAP_SYSLOG to read it.)
    let host_kernel =
        String::from_utf8(Command::new("uname").arg("-r").output().unwrap().stdout).unwrap();
    let sandbox_kernel = d.ok(&["exec", "--", "uname", "-r"], &repo);
    assert_ne!(
        sandbox_kernel.trim(),
        host_kernel.trim(),
        "sandbox shares the host kernel: not gVisor"
    );
    let dmesg = d.cli(&["exec", "--", "dmesg"], &repo);
    assert!(
        !dmesg.status.success(),
        "dmesg must be denied: the sandbox has no CAP_SYSLOG"
    );
    let mountinfo = d.ok(&["exec", "--", "cat", "/proc/self/mountinfo"], &repo);
    let bad = host_mounts_outside_workspace(&mountinfo);
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert_session_volumes(&d.status(&repo).id);
    d.ok(&["down"], &repo);
}
