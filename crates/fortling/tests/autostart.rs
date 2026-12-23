//! D71: clients start the daemon themselves, and can stop and replace it.

use std::path::Path;
use std::process::{Command, Output, Stdio};

struct Env {
    tmp: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        // Short base path: Unix socket paths are limited to ~104 bytes.
        let tmp = tempfile::Builder::new()
            .prefix("agd")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir(tmp.path().join("home")).unwrap();
        Self { tmp }
    }

    fn path(&self) -> &Path {
        self.tmp.path()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_fortling"));
        c.args(args)
            .current_dir(self.path())
            .env("FORTLING_SOCKET", self.path().join("run/fortling.sock"))
            .env("FORTLING_STATE_DIR", self.path().join("state"))
            .env("HOME", self.path().join("home"))
            .env("FORTLING_ENABLE_FAKE_DRIVER", "1")
            .env("FORTLING_PREVIEW_PORT", "0")
            // No engine: the daemon must start without one.
            .env("DOCKER_HOST", "unix:///nonexistent/docker.sock")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn cli(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn pid(&self) -> u32 {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(fortling::client::Client::new(self.path().join("run/fortling.sock")).version())
            .unwrap()
            .pid
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = self.cli(&["daemon", "stop"]);
    }
}

#[test]
fn a_command_starts_the_daemon_which_stays() {
    let e = Env::new();
    assert_eq!(e.ok(&["daemon", "stop"]), "no daemon is running\n");
    assert_eq!(e.ok(&["status", "--all", "--json"]).trim(), "[]");
    let pid = e.pid();
    e.ok(&["status", "--all"]);
    assert_eq!(e.pid(), pid, "the second command uses the same daemon");
    assert!(e.path().join("state/daemon.log").is_file());

    e.ok(&["daemon", "restart"]);
    assert_ne!(e.pid(), pid);

    assert!(e.ok(&["daemon", "stop"]).starts_with("daemon stopped"));
    assert!(!e.path().join("run/fortling.sock").exists());
}

#[test]
fn commands_run_at_once_share_one_daemon() {
    let e = Env::new();
    let runs: Vec<_> = (0..8)
        .map(|_| e.command(&["status", "--all", "--json"]).spawn().unwrap())
        .collect();
    for r in runs {
        let out = r.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let log = std::fs::read_to_string(e.path().join("state/daemon.log")).unwrap();
    assert_eq!(log.matches("fortling daemon listening").count(), 1, "{log}");
}

#[test]
fn a_daemon_that_cannot_start_says_why() {
    let e = Env::new();
    std::fs::create_dir(e.path().join("run")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(e.path().join("run"), std::fs::Permissions::from_mode(0o777)).unwrap();
    let out = e.cli(&["status", "--all"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("writable by other users"), "{err}");
}

#[test]
fn without_docker_up_says_so() {
    let e = Env::new();
    let repo = e.path().join("home/app");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(
        repo.join("agent.yaml"),
        "version: 1\nruntime:\n  driver: docker\n  image: base/node-24\n",
    )
    .unwrap();
    let out = e
        .command(&["up", "--yes"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Install Docker or start it"), "{err}");
}
