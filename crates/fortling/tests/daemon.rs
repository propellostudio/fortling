//! Daemon core against the fake driver: approval, reconcile, file watching,
//! timeouts, drift, persistence.

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling_api::{PendingReason, Phase, UpRequest, UpResponse, exec};
use fortling_driver::{Registry, run_to_completion};
use fortling_driver_fake::{Call, FakeDriver};

const SPEC: &str = "version: 1\nruntime: { driver: fake, resources: { cpus: 2, memory: 4Gi } }\n";

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    spec: std::path::PathBuf,
    state: std::path::PathBuf,
}

fn env(yaml: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, yaml);
    let state = tmp.path().join("state");
    let fake = Arc::new(FakeDriver::default());
    let daemon = new_daemon(&state, fake.clone());
    Env {
        _tmp: tmp,
        fake,
        daemon,
        spec,
        state,
    }
}

fn new_daemon(state: &std::path::Path, fake: Arc<FakeDriver>) -> Arc<Daemon> {
    let mut reg = Registry::new();
    reg.register(fake);
    Daemon::new(
        Config {
            state_dir: state.into(),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: "fortling-proxy:test".into(),
            helper: None,
            secrets: Arc::new(fortling_secrets::MemoryStore::default()),
            test_upstream_roots_pem: None,
            catalog_keys: vec![],
            activity_poll: Duration::from_secs(3600),
        },
        reg,
    )
    .unwrap()
}

impl Env {
    async fn up(&self, approve: Option<String>) -> Result<UpResponse, UpError> {
        self.daemon
            .up(UpRequest {
                spec_path: self.spec.clone(),
                profile: None,
                approve,
            })
            .await
    }
    async fn up_ok(&self) -> UpResponse {
        match self.up(None).await {
            Ok(r) => r,
            Err(UpError::NeedsApproval(n)) => {
                panic!("unexpected approval request: {:?}", n.changes)
            }
            Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
        }
    }
    fn edit(&self, yaml: &str) {
        std::fs::write(&self.spec, yaml).unwrap();
    }
    fn id(&self) -> String {
        fortling_api::session_id(&self.spec)
    }
    fn calls(&self) -> Vec<Call> {
        let c = self.fake.calls();
        self.fake.clear_calls();
        c.into_iter()
            .filter(|c| !matches!(c, Call::Exec(..) | Call::BuildImage(..) | Call::RunTool(..)))
            .collect()
    }
}

/// `up` actions about the sandbox itself (not image builds; see images.rs tests).
fn sandbox_actions(actions: &[String]) -> Vec<&str> {
    actions
        .iter()
        .map(String::as_str)
        .filter(|a| !a.starts_with("built image ") && !a.starts_with("installed "))
        .collect()
}

#[tokio::test]
async fn up_creates_then_is_idempotent() {
    let e = env(SPEC);
    let r = e.up_ok().await;
    assert_eq!(sandbox_actions(&r.actions), ["created sandbox"]);
    assert_eq!(r.session.phase, Phase::Running);
    assert_eq!(e.calls(), [Call::Create(e.id()), Call::Start(e.id())]);
    let r = e.up_ok().await;
    assert_eq!(r.actions, ["no changes"]);
    assert!(e.calls().is_empty());
}

#[tokio::test]
async fn resource_edit_updates_in_place() {
    let e = env(SPEC);
    let first = e.up_ok().await.session.sandbox_id;
    e.calls();
    e.edit(&SPEC.replace("cpus: 2, memory: 4Gi", "cpus: 4, memory: 8Gi"));
    let r = e.up_ok().await;
    assert_eq!(
        r.actions,
        ["updated resources in place: cpus 2 → 4, memory 4Gi → 8Gi"]
    );
    assert!(
        matches!(e.calls().as_slice(), [Call::UpdateResources(_, res)] if res.cpus == 4.0 && res.memory_bytes == 8 << 30)
    );
    assert_eq!(r.session.sandbox_id, first, "same sandbox, not recreated");
    assert_eq!(r.session.cpus, 4.0);
    assert_eq!(r.session.memory_bytes, 8 << 30);
}

#[tokio::test]
async fn widening_needs_matching_approval() {
    let wide = format!("{SPEC}network: {{ egress: {{ allow: [registry.npmjs.org] }} }}\n");
    let e = env(&wide);
    let n = match e.up(None).await {
        Err(UpError::NeedsApproval(n)) => n,
        _ => panic!("expected approval request"),
    };
    assert!(
        n.changes
            .iter()
            .any(|c| c.summary == "+ registry.npmjs.org")
    );
    assert!(e.calls().is_empty(), "nothing created before approval");
    assert!(matches!(
        e.up(Some("wrong".into())).await,
        Err(UpError::NeedsApproval(_))
    ));
    // The file changes after the prompt: the old approval must not apply.
    e.edit(&wide.replace("registry.npmjs.org", "evil.example"));
    assert!(matches!(
        e.up(Some(n.digest.clone())).await,
        Err(UpError::NeedsApproval(_))
    ));
    e.edit(&wide);
    let r = e.up(Some(n.digest)).await.ok().unwrap();
    assert_eq!(
        sandbox_actions(&r.actions),
        ["created sandbox", "egress proxy: allows registry.npmjs.org"]
    );
    // Approved once; the same spec does not ask again.
    assert_eq!(
        e.up_ok().await.actions,
        ["no changes", "egress proxy: allows registry.npmjs.org"]
    );
}

#[tokio::test]
async fn exec_sees_only_the_workspace() {
    let e = env(SPEC);
    e.up_ok().await;
    let (code, out, _) = run_to_completion(e.fake.as_ref(), &e.id(), &["ls", "/"])
        .await
        .unwrap();
    assert_eq!(code, 0);
    let out = String::from_utf8(out).unwrap();
    for entry in out.lines() {
        assert!(
            EXPECTED_ROOT.contains(&entry),
            "unexpected root entry {entry}"
        );
    }
    let (_, mi, _) = run_to_completion(e.fake.as_ref(), &e.id(), &["cat", "/proc/self/mountinfo"])
        .await
        .unwrap();
    let bad = host_mounts_outside_workspace(&String::from_utf8(mi).unwrap());
    assert!(bad.is_empty(), "{bad:#?}");
    // Through the daemon's exec path too.
    let mut s = e
        .daemon
        .exec(
            &e.id(),
            exec::Start {
                cmd: vec!["echo".into(), "hi".into()],
                tty: false,
                stdin: false,
                size: None,
            },
        )
        .await
        .unwrap();
    use futures_util::StreamExt;
    assert!(s.output.next().await.is_some());
    assert_eq!(s.control.exit_code().await.unwrap(), Some(0));
}

#[tokio::test]
async fn spec_and_protected_paths_are_read_only() {
    let e = env(SPEC);
    e.up_ok().await;
    let spec = e.fake.spec(&e.id()).unwrap();
    let ro: Vec<&str> = spec
        .mounts
        .iter()
        .filter(|m| m.readonly)
        .map(|m| m.target.as_str())
        .collect();
    assert_eq!(
        ro,
        [
            "/workspace/.git/hooks",
            "/workspace/.git/config",
            "/workspace/agent.yaml",
            "/usr/share/fortling",
            "/mnt/ro/user",
            "/etc/claude-code/CLAUDE.md"
        ]
    );
    assert_eq!(spec.mounts.iter().filter(|m| !m.readonly).count(), 1);
}

#[tokio::test]
async fn watcher_applies_neutral_in_place_edits() {
    let e = env(SPEC);
    e.up_ok().await;
    e.calls();
    e.edit(&SPEC.replace("cpus: 2", "cpus: 3"));
    e.daemon.on_file_changed(&e.spec).await;
    assert!(matches!(e.calls().as_slice(), [Call::UpdateResources(..)]));
    let s = e.daemon.status(&e.id()).await.unwrap();
    assert_eq!(s.cpus, 3.0);
    assert!(s.pending.is_none());
}

#[tokio::test]
async fn watcher_holds_widening_edits() {
    let e = env(SPEC);
    e.up_ok().await;
    e.calls();
    e.edit(&format!("{SPEC}workspace: {{ protected: [] }}\n"));
    e.daemon.on_file_changed(&e.spec).await;
    assert!(e.calls().is_empty(), "nothing applied");
    let s = e.daemon.status(&e.id()).await.unwrap();
    let p = s.pending.unwrap();
    assert_eq!(p.reason, PendingReason::NeedsApproval);
    assert!(p.changes.iter().any(|c| c.summary == "- .git/hooks"));
    // Still protected.
    assert!(
        e.fake
            .spec(&e.id())
            .unwrap()
            .mounts
            .iter()
            .any(|m| m.target == "/workspace/.git/hooks")
    );
}

#[tokio::test]
async fn watcher_applies_tightening_even_if_it_recreates() {
    let e = env(SPEC);
    std::fs::write(e.spec.parent().unwrap().join(".envrc"), "export X=1\n").unwrap();
    e.up_ok().await;
    e.calls();
    e.edit(&format!("{SPEC}workspace: {{ protected+: [.envrc] }}\n"));
    e.daemon.on_file_changed(&e.spec).await;
    assert_eq!(
        e.calls(),
        [
            Call::Destroy(e.id()),
            Call::Create(e.id()),
            Call::Start(e.id())
        ]
    );
    assert!(
        e.fake
            .spec(&e.id())
            .unwrap()
            .mounts
            .iter()
            .any(|m| m.target == "/workspace/.envrc" && m.readonly)
    );
}

#[tokio::test]
async fn watcher_defers_neutral_restarts_and_rejects_invalid() {
    let e = env(SPEC);
    e.up_ok().await;
    e.calls();
    e.edit(&SPEC.replace("driver: fake,", "driver: fake, image: base/python-3.13,"));
    e.daemon.on_file_changed(&e.spec).await;
    assert!(e.calls().is_empty());
    assert_eq!(
        e.daemon
            .status(&e.id())
            .await
            .unwrap()
            .pending
            .unwrap()
            .reason,
        PendingReason::NeedsRestart
    );
    // `up` applies it.
    assert_eq!(
        sandbox_actions(&e.up_ok().await.actions)[0],
        "recreated sandbox (image, isolation, mounts or environment changed)"
    );

    e.edit("version: 1\nnetwork: { egress: { default: maybe } }\n");
    e.daemon.on_file_changed(&e.spec).await;
    let s = e.daemon.status(&e.id()).await.unwrap();
    assert_eq!(s.pending.unwrap().reason, PendingReason::Invalid);
    assert!(s.last_error.unwrap().contains("/network/egress/default"));
    assert_eq!(s.phase, Phase::Running, "last good spec stays applied");
}

#[tokio::test]
async fn timeout_stops_and_up_restarts() {
    let e = env(&SPEC.replace("memory: 4Gi", "memory: 4Gi, timeout: 1h"));
    e.up_ok().await;
    e.calls();
    e.fake
        .set_started_at(&e.id(), SystemTime::now() - Duration::from_secs(3601));
    e.daemon.tick().await;
    assert_eq!(e.calls(), [Call::Stop(e.id())]);
    let s = e.daemon.status(&e.id()).await.unwrap();
    assert_eq!(s.phase, Phase::Expired);
    assert!(s.warnings.iter().any(|w| w.contains("timeout")));
    // Expired sandboxes are not revived by the drift loop...
    e.daemon.tick().await;
    assert!(e.calls().is_empty());
    // ...only by `up`.
    assert_eq!(e.up_ok().await.actions, ["started sandbox"]);
    assert_eq!(
        e.daemon.status(&e.id()).await.unwrap().phase,
        Phase::Running
    );
}

#[tokio::test]
async fn drift_is_repaired_but_stop_is_respected() {
    let e = env(SPEC);
    e.up_ok().await;
    e.fake.vanish(&e.id());
    e.calls();
    e.daemon.tick().await;
    assert_eq!(e.calls(), [Call::Create(e.id()), Call::Start(e.id())]);
    e.daemon.stop(&e.id()).await.unwrap();
    e.calls();
    e.daemon.tick().await;
    assert!(e.calls().is_empty(), "a stopped session stays stopped");
    assert_eq!(
        e.daemon.status(&e.id()).await.unwrap().phase,
        Phase::Stopped
    );
}

#[tokio::test]
async fn sessions_persist_across_restarts_and_down_forgets() {
    let e = env(SPEC);
    e.up_ok().await;
    let again = new_daemon(&e.state, e.fake.clone());
    assert_eq!(again.list().await.len(), 1);
    // The session's record and folder are private.
    use std::os::unix::fs::PermissionsExt;
    for (name, mode) in [(format!("{}.json", e.id()), 0o600), (e.id(), 0o700)] {
        let m = std::fs::metadata(e.state.join("sessions").join(&name)).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, mode, "{name}");
    }
    assert!(again.down(&e.id()).await.unwrap());
    assert!(again.list().await.is_empty());
    assert!(new_daemon(&e.state, e.fake.clone()).list().await.is_empty());
}

#[tokio::test]
async fn unknown_driver_is_a_clear_error() {
    let e = env("version: 1\nruntime: { driver: firecracker }\n");
    match e.up(None).await {
        Err(UpError::Invalid(err)) => {
            assert!(format!("{err:#}").contains("unknown runtime.driver 'firecracker'"))
        }
        _ => panic!("expected invalid"),
    }
}
