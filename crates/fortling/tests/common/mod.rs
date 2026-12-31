//! Helpers shared by the fortling integration tests.
#![allow(dead_code)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use fortling_api::SessionStatus;

/// Filesystem types that never expose host paths.
const PSEUDO_FS: &[&str] = &[
    "proc",
    "sysfs",
    "tmpfs",
    "devpts",
    "mqueue",
    "cgroup",
    "cgroup2",
    "overlay",
    "shm",
    "devtmpfs",
    // gVisor's own in-sandbox /dev (anything host-backed shows up as 9p and stays checked).
    "dev",
    "securityfs",
    "debugfs",
    "bpf",
    "tracefs",
    "fusectl",
    "hugetlbfs",
    "nsfs",
];

/// Mount points Docker itself manages (generated files, not user host paths).
const RUNTIME_FILES: &[&str] = &["/etc/hosts", "/etc/hostname", "/etc/resolv.conf"];

/// Host files allowed only read-only: the engine's `docker-init` (tini, from
/// `init: true`, reaps orphaned processes), the trust files fortling writes for
/// sandboxes with secrets (public roots + the sandbox CA certificate; never a key),
/// and the session's own copies of its docs, note and the user's shared files.
const RUNTIME_BINARIES_RO: &[&str] = &[
    "/usr/sbin/docker-init",
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/fortling/ca.pem",
    "/usr/share/fortling",
    "/mnt/ro/user",
    "/etc/claude-code/CLAUDE.md",
];

/// From `/proc/self/mountinfo`, every mount that could expose a host path
/// anywhere other than /workspace. Must be empty.
pub fn host_mounts_outside_workspace(mountinfo: &str) -> Vec<String> {
    host_mounts_outside_workspace_impl(mountinfo)
}

/// The sandbox container mounts exactly its own home and cache volumes, and
/// no other named volume.
pub fn assert_session_volumes(id: &str) {
    let out = Command::new("docker")
        .args([
            "inspect",
            "--format",
            "{{range .Mounts}}{{if eq .Type \"volume\"}}{{.Name}}={{.Destination}}\n{{end}}{{end}}",
            id,
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "docker inspect {id} failed");
    let mut got: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            format!("{id}-cache=/var/cache/fortling"),
            format!("{id}-home=/home/agent")
        ]
    );
}

#[cfg(test)]
#[test]
fn only_the_session_volumes_are_allowed() {
    let home = "435 420 252:0 /var/lib/docker/volumes/s1-home/_data /home/agent rw,relatime master:1 - ext4 /dev/sda rw";
    let cache = "437 420 252:0 /var/lib/docker/volumes/s1-cache/_data /var/cache/fortling rw - ext4 /dev/sda rw";
    let gvisor = "28 18 0:36 / /home/agent rw - 9p none rw,trans=fd";
    assert!(host_mounts_outside_workspace(&format!("{home}\n{cache}\n{gvisor}")).is_empty());
    let orbstack =
        "1324 1310 0:39 /docker/volumes/s1-home/_data /home/agent rw - btrfs /dev/vdb1 rw";
    assert!(host_mounts_outside_workspace(orbstack).is_empty());
    for bad in [
        // A host directory at the home target.
        "1 2 252:0 /home/u /home/agent rw - ext4 /dev/sda rw",
        // A volume elsewhere, or the wrong volume at a target.
        "1 2 252:0 /var/lib/docker/volumes/s1-home/_data /etc/x rw - ext4 /dev/sda rw",
        "1 2 252:0 /var/lib/docker/volumes/s1-cache/_data /home/agent rw - ext4 /dev/sda rw",
        "1 2 252:0 /var/lib/docker/volumes/../../../root-home/_data /home/agent rw - ext4 /dev/sda rw",
        "1 2 0:36 / /etc/x rw - 9p none rw",
    ] {
        assert_eq!(host_mounts_outside_workspace(bad).len(), 1, "{bad}");
    }
}

#[cfg(test)]
#[test]
fn runtime_binary_must_be_read_only() {
    let ro = "417 408 252:0 /usr/libexec/docker/docker-init /usr/sbin/docker-init ro,relatime - ext4 /dev/sda rw";
    let rw = "417 408 252:0 /usr/libexec/docker/docker-init /usr/sbin/docker-init rw,relatime - ext4 /dev/sda rw";
    let other = "418 408 252:0 /home/u/.ssh /mnt/ssh ro,relatime - ext4 /dev/sda rw";
    assert!(host_mounts_outside_workspace(ro).is_empty());
    assert_eq!(host_mounts_outside_workspace(rw).len(), 1);
    assert_eq!(host_mounts_outside_workspace(other).len(), 1);
}

fn host_mounts_outside_workspace_impl(mountinfo: &str) -> Vec<String> {
    let mut bad = vec![];
    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let fields: Vec<&str> = left.split_whitespace().collect();
        let fstype = right.split_whitespace().next().unwrap_or("");
        if fields.len() < 5 {
            continue;
        }
        let mountpoint = fields[4];
        let readonly = fields
            .get(5)
            .is_some_and(|o| o.split(',').any(|f| f == "ro"));
        if RUNTIME_BINARIES_RO.contains(&mountpoint) && readonly {
            continue;
        }
        // The per-repo home and cache (D47): Docker named volumes at exactly
        // these targets. runc shows the volume's path; gVisor serves it over
        // 9p from "/". `assert_session_volumes` checks which volumes they are.
        let root = fields[3];
        let volume = |suffix: &str| {
            // OrbStack keeps Docker's data in a btrfs subvolume, so its
            // volume paths start at /docker.
            root.strip_prefix("/var/lib/docker/volumes/")
                .or_else(|| root.strip_prefix("/docker/volumes/"))
                .and_then(|r| r.strip_suffix(&format!("{suffix}/_data")))
                .is_some_and(|name| !name.is_empty() && !name.contains('/'))
                || (fstype == "9p" && root == "/")
        };
        if (mountpoint == "/home/agent" && volume("-home"))
            || (mountpoint == "/var/cache/fortling" && volume("-cache"))
        {
            continue;
        }
        let in_workspace = mountpoint == "/workspace" || mountpoint.starts_with("/workspace/");
        if in_workspace
            || mountpoint == "/"
            || RUNTIME_FILES.contains(&mountpoint)
            || PSEUDO_FS.contains(&fstype)
        {
            continue;
        }
        bad.push(line.to_string());
    }
    bad
}

/// Root entries a stock Debian-based image has, plus /workspace.
pub const EXPECTED_ROOT: &[&str] = &[
    "bin",
    "boot",
    "dev",
    "etc",
    "home",
    "lib",
    "lib64",
    "media",
    "mnt",
    "opt",
    "proc",
    "root",
    "run",
    "sbin",
    "srv",
    "sys",
    "tmp",
    "usr",
    "var",
    "workspace",
    ".dockerenv",
];

pub fn write_repo(dir: &std::path::Path, yaml: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    std::fs::write(dir.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(dir.join("README.md"), "hello\n").unwrap();
    let p = dir.join("agent.yaml");
    std::fs::write(&p, yaml).unwrap();
    p.canonicalize().unwrap()
}

pub struct Daemon {
    child: Child,
    pub socket: PathBuf,
    pub state: PathBuf,
    pub home: PathBuf,
    _tmp: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn start_daemon() -> Daemon {
    start_daemon_with(&[])
}

/// Start `fortling daemon` with its own socket, state and HOME, plus `envs`.
pub fn start_daemon_with(envs: &[(&str, &str)]) -> Daemon {
    // Short base path: Unix socket paths are limited to ~104 bytes.
    let tmp = tempfile::Builder::new()
        .prefix("agd")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = tmp.path().join("run/fortling.sock");
    let state = tmp.path().join("state");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_fortling"))
        .arg("daemon")
        .env("FORTLING_SOCKET", &socket)
        .env("FORTLING_STATE_DIR", &state)
        .env("FORTLING_ENABLE_FAKE_DRIVER", "1")
        .env("FORTLING_TICK_MS", "500")
        .env("HOME", &home)
        // Tests run daemons side by side: a free preview port each.
        .env("FORTLING_PREVIEW_PORT", "0")
        .envs(envs.iter().copied())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(Instant::now() < deadline, "daemon did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    Daemon {
        child,
        socket,
        state,
        home,
        _tmp: tmp,
    }
}

impl Daemon {
    pub fn cli(&self, args: &[&str], cwd: &Path) -> Output {
        self.cli_stdin(args, cwd, None)
    }

    pub fn cli_stdin(&self, args: &[&str], cwd: &Path, stdin: Option<&[u8]>) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fortling"))
            .args(args)
            .current_dir(cwd)
            .env("FORTLING_SOCKET", &self.socket)
            .env("FORTLING_STATE_DIR", &self.state)
            .env("HOME", &self.home)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = stdin {
            child.stdin.take().unwrap().write_all(input).unwrap();
        }
        child.wait_with_output().unwrap()
    }

    pub fn ok(&self, args: &[&str], cwd: &Path) -> String {
        let out = self.cli(args, cwd);
        assert!(
            out.status.success(),
            "fortling {args:?} failed\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    pub fn status(&self, cwd: &Path) -> SessionStatus {
        let v: Vec<SessionStatus> =
            serde_json::from_str(&self.ok(&["status", "--json"], cwd)).unwrap();
        v.into_iter().next().expect("one session")
    }
}

/// Runs `fortling down` for a repo when dropped, so a failing test does not leave
/// a sandbox behind on the engine.
pub struct DownOnDrop<'a> {
    pub d: &'a Daemon,
    pub repo: PathBuf,
}

impl Drop for DownOnDrop<'_> {
    fn drop(&mut self) {
        let _ = self.d.cli(&["down"], &self.repo);
    }
}

/// Whether a Docker engine is reachable. With `FORTLING_REQUIRE_DOCKER=1` (CI and
/// the test VM) a missing engine fails the test instead of skipping it.
pub fn docker_available() -> Result<(), String> {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let r = rt.block_on(async {
        let d = fortling_driver_docker::DockerDriver::connect().map_err(|e| e.to_string())?;
        d.ping().await.map_err(|e| e.to_string())
    });
    if let Err(e) = &r
        && std::env::var("FORTLING_REQUIRE_DOCKER").as_deref() == Ok("1")
    {
        panic!("FORTLING_REQUIRE_DOCKER=1 but no Docker engine is reachable: {e}");
    }
    r
}

/// Same, for the gVisor tier (`FORTLING_REQUIRE_GVISOR=1`).
pub fn require_gvisor() -> bool {
    std::env::var("FORTLING_REQUIRE_GVISOR").as_deref() == Ok("1")
}
