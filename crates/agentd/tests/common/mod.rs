//! Helpers shared by the agentd integration tests.
#![allow(dead_code)]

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

/// Runtime binaries bind-mounted from the engine's installation. Allowed only
/// read-only: `docker-init` (tini, from `init: true`) reaps orphaned processes.
const RUNTIME_BINARIES_RO: &[&str] = &["/usr/sbin/docker-init"];

/// From `/proc/self/mountinfo`, every mount that could expose a host path
/// anywhere other than /workspace. Must be empty.
pub fn host_mounts_outside_workspace(mountinfo: &str) -> Vec<String> {
    host_mounts_outside_workspace_impl(mountinfo)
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
