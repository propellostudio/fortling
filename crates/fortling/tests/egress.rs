//! Egress and secrets in the daemon, against the fake driver: what the sandbox
//! gets, what the proxy is told, and how edits, crashes and restarts are handled.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling_api::{PendingReason, UpRequest, UpResponse};
use fortling_driver::{NetworkSpec, Registry, run_to_completion};
use fortling_driver_fake::{Call, FakeDriver};
use fortling_secrets::{MemoryStore, SecretStore, SecretValue};

const REAL: &str = "sk-ant-REAL-0123456789abcdef";
const SPEC: &str = "version: 1
runtime: { driver: fake }
network: { egress: { allow: [api.anthropic.com, registry.npmjs.org] } }
secrets:
  ANTHROPIC_API_KEY:
    from: keychain://fortling/anthropic-api-key
    hosts: [api.anthropic.com]
";

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    store: Arc<MemoryStore>,
    daemon: Arc<Daemon>,
    spec: std::path::PathBuf,
    state: std::path::PathBuf,
}

fn new_daemon(
    state: &std::path::Path,
    fake: Arc<FakeDriver>,
    store: Arc<MemoryStore>,
) -> Arc<Daemon> {
    let mut reg = Registry::new();
    reg.register(fake);
    Daemon::new(
        Config {
            state_dir: state.into(),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: "fortling-proxy:test".into(),
            helper: None,
            secrets: store,
            test_upstream_roots_pem: None,
            catalog_keys: vec![],
            activity_poll: Duration::from_secs(3600),
        },
        reg,
    )
    .unwrap()
}

fn env(yaml: &str, with_key: bool) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, yaml);
    let state = tmp.path().join("state");
    let fake = Arc::new(FakeDriver::default());
    let store = Arc::new(MemoryStore::default());
    if with_key {
        store
            .set(
                &"keychain://fortling/anthropic-api-key".parse().unwrap(),
                &SecretValue::new(REAL),
            )
            .unwrap();
    }
    let daemon = new_daemon(&state, fake.clone(), store.clone());
    Env {
        _tmp: tmp,
        fake,
        store,
        daemon,
        spec,
        state,
    }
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
    /// `up`, approving whatever it asks for.
    async fn up_yes(&self) -> UpResponse {
        match self.up(None).await {
            Ok(r) => r,
            Err(UpError::NeedsApproval(n)) => match self.up(Some(n.digest)).await {
                Ok(r) => r,
                Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
                Err(UpError::NeedsApproval(_)) => panic!("approval loop"),
            },
            Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
        }
    }
    fn id(&self) -> String {
        fortling_api::session_id(&self.spec)
    }
    fn configs(&self) -> Vec<serde_json::Value> {
        self.fake.proxy_configs(&self.id())
    }
    fn last_config(&self) -> serde_json::Value {
        self.configs().pop().expect("the proxy got a config")
    }
    async fn sandbox_env(&self) -> String {
        let (_, out, _) = run_to_completion(self.fake.as_ref(), &self.id(), &["env"])
            .await
            .unwrap();
        String::from_utf8(out).unwrap()
    }
    fn creates(&self) -> usize {
        self.fake
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::Create(_)))
            .count()
    }
}

#[tokio::test]
async fn sandbox_sees_only_a_placeholder_and_the_proxy_gets_the_value() {
    let e = env(SPEC, true);
    let r = e.up_yes().await;
    assert!(
        r.actions
            .iter()
            .any(|a| a.contains("egress proxy: allows api.anthropic.com")),
        "{:?}",
        r.actions
    );

    let spec = e.fake.spec(&e.id()).unwrap();
    let NetworkSpec::Proxied(p) = &spec.network else {
        panic!("expected a proxied sandbox, got {:?}", spec.network)
    };
    assert_eq!(p.image, "fortling-proxy:test");
    let env_out = e.sandbox_env().await;
    assert!(
        !env_out.contains(REAL),
        "real key in sandbox env:\n{env_out}"
    );
    let ph = env_out
        .lines()
        .find_map(|l| l.strip_prefix("ANTHROPIC_API_KEY="))
        .expect("placeholder in env");
    assert!(ph.starts_with("agp_placeholder_"), "{ph}");
    assert!(env_out.contains("NODE_EXTRA_CA_CERTS=/etc/fortling/ca.pem"));
    // Nothing secret in the sandbox spec at all (env, mounts, labels).
    assert!(!format!("{spec:?}").contains(REAL));

    let cfg = e.last_config();
    assert_eq!(
        cfg["egress"]["allow"],
        serde_json::json!(["api.anthropic.com", "registry.npmjs.org"])
    );
    assert_eq!(cfg["egress"]["default_allow"], false);
    assert_eq!(cfg["egress"]["private_networks"], false);
    assert_eq!(cfg["listen"]["ip"], "10.89.0.2");
    let s = &cfg["secrets"][0];
    assert_eq!(s["name"], "ANTHROPIC_API_KEY");
    assert_eq!(s["placeholder"], ph);
    assert_eq!(s["value"], REAL);
    assert_eq!(s["hosts"], serde_json::json!(["api.anthropic.com"]));
    assert_eq!(
        s["inject"],
        serde_json::json!({"headers": true, "query": false, "body": false})
    );
    assert!(
        cfg["ca"]["key_pem"]
            .as_str()
            .unwrap()
            .contains("PRIVATE KEY")
    );

    // The CA key stays private on the host and is never mounted.
    use std::os::unix::fs::PermissionsExt;
    let key = e.state.join("sessions").join(e.id()).join("ca.key");
    assert_eq!(
        std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(spec.mounts.iter().all(|m| !m.host.ends_with("ca.key")));
    // The persisted session record holds placeholders, never values.
    let rec =
        std::fs::read_to_string(e.state.join("sessions").join(format!("{}.json", e.id()))).unwrap();
    assert!(rec.contains(ph) && !rec.contains(REAL));
}

#[tokio::test]
async fn no_egress_and_no_secrets_means_no_network_and_no_proxy() {
    let e = env("version: 1\nruntime: { driver: fake }\n", false);
    e.up_yes().await;
    assert_eq!(e.fake.spec(&e.id()).unwrap().network, NetworkSpec::None);
    assert_eq!(e.fake.proxy_channels_opened(&e.id()), 0);
}

#[tokio::test]
async fn egress_without_secrets_needs_no_ca() {
    let e = env(
        "version: 1\nruntime: { driver: fake }\nnetwork: { egress: { allow: [example.org] } }\n",
        false,
    );
    e.up_yes().await;
    let cfg = e.last_config();
    assert!(cfg["ca"].is_null());
    assert_eq!(cfg["secrets"], serde_json::json!([]));
    assert!(!e.sandbox_env().await.contains("NODE_EXTRA_CA_CERTS"));
}

#[tokio::test]
async fn missing_secret_fails_up_with_a_hint_and_creates_nothing() {
    let e = env(SPEC, false);
    let n = match e.up(None).await {
        Err(UpError::NeedsApproval(n)) => n,
        _ => panic!("expected approval first"),
    };
    match e.up(Some(n.digest)).await {
        Err(UpError::Invalid(err)) => {
            let msg = format!("{err:#}");
            assert!(
                msg.contains("fortling secrets set keychain://fortling/anthropic-api-key"),
                "{msg}"
            );
        }
        Ok(_) => panic!("up succeeded without the secret"),
        Err(UpError::Failed(e)) => panic!("{e:#}"),
        Err(UpError::NeedsApproval(_)) => panic!("approval loop"),
    }
    assert_eq!(e.creates(), 0);
}

#[tokio::test]
async fn tightening_egress_applies_in_place_widening_is_held() {
    let e = env(SPEC, true);
    e.up_yes().await;
    e.fake.clear_calls();
    let before = e.configs().len();

    // Remove registry.npmjs.org: tightens, applied live without touching the sandbox.
    std::fs::write(&e.spec, SPEC.replace(", registry.npmjs.org", "")).unwrap();
    e.daemon.on_file_changed(&e.spec).await;
    assert_eq!(e.creates(), 0, "no recreate for an egress edit");
    assert!(!e.fake.calls().iter().any(|c| matches!(c, Call::Destroy(_))));
    assert_eq!(e.configs().len(), before + 1);
    assert_eq!(
        e.last_config()["egress"]["allow"],
        serde_json::json!(["api.anthropic.com"])
    );

    // Add a host: widens, held for approval; the proxy is not told.
    std::fs::write(&e.spec, SPEC.replace("registry.npmjs.org", "evil.example")).unwrap();
    e.daemon.on_file_changed(&e.spec).await;
    let st = e.daemon.status(&e.id()).await.unwrap();
    assert_eq!(st.pending.unwrap().reason, PendingReason::NeedsApproval);
    assert_eq!(e.configs().len(), before + 1);
    assert_eq!(
        e.last_config()["egress"]["allow"],
        serde_json::json!(["api.anthropic.com"])
    );
}

#[tokio::test]
async fn removing_a_secret_applies_at_once() {
    let e = env(SPEC, true);
    e.up_yes().await;
    let no_secret = "version: 1\nruntime: { driver: fake }\nnetwork: { egress: { allow: [api.anthropic.com] } }\n";
    std::fs::write(&e.spec, no_secret).unwrap();
    e.daemon.on_file_changed(&e.spec).await;
    assert_eq!(e.last_config()["secrets"], serde_json::json!([]));
    assert!(!e.sandbox_env().await.contains("ANTHROPIC_API_KEY"));
}

#[tokio::test]
async fn a_dead_proxy_is_restarted_and_reconfigured() {
    let e = env(SPEC, true);
    e.up_yes().await;
    let n = e.configs().len();
    e.fake.kill_proxy(&e.id());
    e.daemon.tick().await;
    assert_eq!(
        e.configs().len(),
        n + 1,
        "config pushed again after restart"
    );
    assert!(
        e.fake
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::Start(_)))
            .count()
            >= 2
    );
    assert!(e.daemon.status(&e.id()).await.unwrap().last_error.is_none());
}

#[tokio::test]
async fn a_restarted_daemon_waits_for_start_to_read_the_keychain() {
    let e = env(SPEC, true);
    e.up_yes().await;
    assert_eq!(e.store.reads(), 1, "up reads the key once");
    let ph = e.last_config()["secrets"][0]["placeholder"].clone();
    let opened = e.fake.proxy_channels_opened(&e.id());

    // Restarted: the background loop does not read the keychain (on macOS,
    // a prompt nobody asked for, repeated every tick if denied). The proxy
    // stays unconfigured, so the sandbox has no network meanwhile.
    let again = new_daemon(&e.state, e.fake.clone(), e.store.clone());
    for _ in 0..3 {
        again.tick().await;
    }
    assert_eq!(e.store.reads(), 1, "no keychain read without Start");
    assert_eq!(e.fake.proxy_channels_opened(&e.id()), opened);
    let st = again.status(&e.id()).await.unwrap();
    assert!(st.last_error.unwrap().contains("click Start"));

    // An edit that would apply at once waits for Start too.
    std::fs::write(&e.spec, SPEC.replace(", registry.npmjs.org", "")).unwrap();
    again.on_file_changed(&e.spec).await;
    assert_eq!(e.store.reads(), 1);
    let st = again.status(&e.id()).await.unwrap();
    assert_eq!(st.pending.unwrap().reason, PendingReason::NeedsRestart);

    // Start: one read, reattached, same placeholder, no recreate.
    let r = again
        .up(UpRequest {
            spec_path: e.spec.clone(),
            profile: None,
            approve: None,
        })
        .await;
    assert!(r.is_ok(), "narrowing needs no approval");
    assert_eq!(e.store.reads(), 2);
    assert_eq!(e.fake.proxy_channels_opened(&e.id()), opened + 1);
    assert_eq!(e.last_config()["secrets"][0]["placeholder"], ph);
    assert_eq!(e.creates(), 1, "no recreate after a daemon restart");
    let st = again.status(&e.id()).await.unwrap();
    assert!(st.last_error.is_none() && st.pending.is_none(), "{st:?}");
}

#[tokio::test]
async fn background_work_reuses_the_value_from_start() {
    // Within one daemon run, a dead proxy and a tightening edit are handled
    // without reading the keychain again.
    let e = env(SPEC, true);
    e.up_yes().await;
    e.fake.kill_proxy(&e.id());
    e.daemon.tick().await;
    std::fs::write(&e.spec, SPEC.replace(", registry.npmjs.org", "")).unwrap();
    e.daemon.on_file_changed(&e.spec).await;
    assert_eq!(e.store.reads(), 1);
    let cfg = e.last_config();
    assert_eq!(
        cfg["egress"]["allow"],
        serde_json::json!(["api.anthropic.com"])
    );
    assert_eq!(cfg["secrets"][0]["value"], REAL);
}

#[tokio::test]
async fn a_restarted_daemon_reattaches_by_itself_without_keychain_secrets() {
    let e = env(
        "version: 1\nruntime: { driver: fake }\nnetwork: { egress: { allow: [registry.npmjs.org] } }\n",
        false,
    );
    e.up_yes().await;
    let opened = e.fake.proxy_channels_opened(&e.id());
    let again = new_daemon(&e.state, e.fake.clone(), e.store.clone());
    again.tick().await;
    assert_eq!(e.fake.proxy_channels_opened(&e.id()), opened + 1);
    assert!(again.status(&e.id()).await.unwrap().last_error.is_none());
}

#[tokio::test]
async fn proxy_events_land_in_the_session_log() {
    let e = env(SPEC, true);
    e.up_yes().await;
    assert!(e.fake.proxy_emit(
        &e.id(),
        r#"{"type":"event","kind":"dns","name":"example.com","qtype":"A","allowed":false,"rule":"network.egress.default: deny (no allow rule matches)"}"#
    ));
    assert!(e.fake.proxy_emit(
        &e.id(),
        r#"{"type":"event","kind":"http","host":"api.anthropic.com","method":"POST","path":"/v1/messages","allowed":true,"rule":"network.egress.allow: api.anthropic.com","status":200,"secrets":["ANTHROPIC_API_KEY"]}"#
    ));
    let mut log = vec![];
    for _ in 0..50 {
        log = e.daemon.log(&e.id(), 10, None).unwrap();
        if log.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(log.len(), 2, "{log:?}");
    assert_eq!(log[0]["source"], "egress");
    assert_eq!(log[0]["kind"], "dns");
    assert_eq!(log[0]["allowed"], false);
    assert_eq!(log[1]["secrets"], serde_json::json!(["ANTHROPIC_API_KEY"]));
    assert!(log[0]["ts"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn down_removes_the_ca_and_session_files() {
    let e = env(SPEC, true);
    e.up_yes().await;
    let dir = e.state.join("sessions").join(e.id());
    assert!(dir.join("ca.key").exists());
    assert!(e.daemon.down(&e.id()).await.unwrap());
    assert!(!dir.exists());
}
