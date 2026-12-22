//! M5.6 against the fake driver: the agent catalog is data. A signed update
//! adds an agent or a start-up host without rebuilding fortling; a new host for
//! a credential waits for the user's approval; a tampered catalog is refused.

mod common;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling_api::{AuthUpdate, UpRequest, UpResponse};
use fortling_catalog::{Catalog, Store};
use fortling_driver::Registry;
use fortling_driver_fake::FakeDriver;
use fortling_policy::Direction;
use fortling_secrets::MemoryStore;

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    spec: std::path::PathBuf,
    state: std::path::PathBuf,
    key: Vec<u8>,
    public: [u8; 32],
}

fn env(yaml: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, yaml);
    let fake = Arc::new(FakeDriver::default());
    let mut reg = Registry::new();
    reg.register(fake.clone());
    // A signing key of our own, trusted by this daemon only.
    let (key, public) = fortling_catalog::keygen().unwrap();
    let public: [u8; 32] = base64::engine::general_purpose::STANDARD
        .decode(public)
        .unwrap()
        .try_into()
        .unwrap();
    let state = tmp.path().join("state");
    let daemon = Daemon::new(
        Config {
            state_dir: state.clone(),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: "fortling-proxy:test".into(),
            helper: None,
            secrets: Arc::new(MemoryStore::default()),
            test_upstream_roots_pem: None,
            catalog_keys: vec![public],
            activity_poll: Duration::from_secs(3600),
        },
        reg,
    )
    .unwrap();
    Env {
        _tmp: tmp,
        fake,
        daemon,
        spec,
        state,
        key,
        public,
    }
}

impl Env {
    fn id(&self) -> String {
        fortling_api::session_id(&self.spec)
    }
    async fn up(&self, approve: Option<String>) -> Result<UpResponse, UpError> {
        self.daemon
            .up(UpRequest {
                spec_path: self.spec.clone(),
                profile: None,
                approve,
            })
            .await
    }
    /// Sign and install a catalog derived from the built-in one.
    fn publish(&self, serial: u64, f: impl FnOnce(&mut Catalog)) -> Result<Vec<String>, String> {
        let mut c = fortling_catalog::builtin().clone();
        c.serial = serial;
        f(&mut c);
        let bytes = serde_json::to_vec_pretty(&c).unwrap();
        let sig = fortling_catalog::sign(&self.key, &bytes).unwrap();
        Store::with_keys(&self.state, vec![self.public])
            .install(&bytes, &sig)
            .map(|r| r.changes)
            .map_err(|e| e.to_string())
    }
    async fn connect(&self, agent: &str, credential: &str) {
        self.daemon
            .set_auth(
                agent,
                AuthUpdate {
                    credential: Some(credential.into()),
                    value: Some("sk-fake-value".into()),
                },
            )
            .await
            .unwrap();
    }
    fn env_var(&self, name: &str) -> Option<String> {
        self.fake
            .sandbox_spec(&self.id())
            .unwrap()
            .env
            .get(name)
            .cloned()
    }
}

fn ok(r: Result<UpResponse, UpError>) -> UpResponse {
    match r {
        Ok(r) => r,
        Err(UpError::NeedsApproval(n)) => panic!("unexpected approval: {:?}", n.changes),
        Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
    }
}

fn approval(r: Result<UpResponse, UpError>) -> fortling_api::NeedsApproval {
    match r {
        Err(UpError::NeedsApproval(n)) => n,
        Ok(r) => panic!("unexpected success: {:?}", r.actions),
        Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
    }
}

fn egress(r: &UpResponse) -> &str {
    r.actions
        .iter()
        .find(|a| a.starts_with("egress proxy: "))
        .map(String::as_str)
        .unwrap_or("")
}

const CLAUDE: &str =
    "version: 1\nagent: { name: claude-code, version: 1.0.0 }\nruntime: { driver: fake }\n";

#[tokio::test]
async fn a_catalog_update_adds_an_agent_without_a_new_fortling() {
    let e = env(
        "version: 1\nagent: { name: aider, command: [aider], version: 0.86.1 }\nruntime: { driver: fake }\n",
    );
    // Unknown to the built-in catalog: no CLI layer, no sign-in.
    let r = ok(e.up(None).await);
    assert!(
        r.warnings.iter().all(|w| !w.contains("aider")),
        "{:?}",
        r.warnings
    );
    assert!(e.fake.images().keys().all(|t| !t.contains("aider")));
    assert!(
        e.daemon
            .set_auth("aider", AuthUpdate::default())
            .await
            .is_err()
    );

    let changes = e
        .publish(2, |c| {
            let mut a = c.agents["codex"].clone();
            a.label = "Aider".into();
            a.command = vec!["aider".into()];
            a.npm = "aider-cli".into();
            a.bin = "aider".into();
            a.egress = vec!["pypi.org".into()];
            c.agents.insert("aider".into(), a);
        })
        .unwrap();
    assert_eq!(changes, ["+ agent aider (Aider)"]);

    // Its sign-in reuses the OpenAI key's approved host: no approval needed.
    e.connect("aider", "api-key").await;
    let status = e.daemon.auth().await.unwrap();
    let aider = status.iter().find(|a| a.agent == "aider").unwrap();
    assert_eq!(aider.hosts, ["api.openai.com"]);
    assert!(aider.pending_hosts.is_empty());

    let r = ok(e.up(None).await);
    let (tag, build) = e
        .fake
        .images()
        .into_iter()
        .find(|(t, _)| t.starts_with("fortling-agent-aider:0.86.1-node-24-"))
        .expect("aider layer built");
    assert!(
        build.dockerfile.contains("aider-cli@0.86.1"),
        "{}",
        build.dockerfile
    );
    assert!(build.dockerfile.contains("&& aider --version"));
    assert_eq!(e.fake.sandbox_spec(&e.id()).unwrap().image, tag);
    assert_eq!(
        egress(&r),
        "egress proxy: allows api.openai.com, pypi.org; secrets as placeholders: OPENAI_API_KEY"
    );
    assert!(
        e.env_var("OPENAI_API_KEY")
            .unwrap()
            .starts_with("agp_placeholder_")
    );
    let agents = e.daemon.agents(false).await.unwrap();
    assert!(
        agents
            .iter()
            .any(|a| a.name == "aider" && a.package == "aider-cli")
    );
}

#[tokio::test]
async fn a_new_start_up_host_applies_like_any_user_layer_change() {
    let e = env(CLAUDE);
    e.connect("claude-code", "subscription").await;
    let r = ok(e.up(None).await);
    assert_eq!(
        egress(&r),
        "egress proxy: allows api.anthropic.com, platform.claude.com; secrets as placeholders: CLAUDE_CODE_OAUTH_TOKEN"
    );
    e.publish(2, |c| {
        c.agents
            .get_mut("claude-code")
            .unwrap()
            .egress
            .push("statsig.anthropic.com".into());
    })
    .unwrap();
    let r = ok(e.up(None).await);
    assert!(
        egress(&r).starts_with(
            "egress proxy: allows api.anthropic.com, platform.claude.com, statsig.anthropic.com;"
        ),
        "{:?}",
        r.actions
    );
}

#[tokio::test]
async fn a_new_credential_host_is_held_for_approval() {
    let e = env(CLAUDE);
    e.connect("claude-code", "subscription").await;
    ok(e.up(None).await);
    let first = e.env_var("CLAUDE_CODE_OAUTH_TOKEN").unwrap();

    let changes = e
        .publish(2, |c| {
            c.agents.get_mut("claude-code").unwrap().credentials[0]
                .hosts
                .push("api2.anthropic.com".into());
        })
        .unwrap();
    assert_eq!(
        changes,
        ["claude-code credential subscription hosts: + api2.anthropic.com"]
    );
    let status = e.daemon.auth().await.unwrap();
    let claude = status.iter().find(|a| a.agent == "claude-code").unwrap();
    assert_eq!(claude.hosts, ["api.anthropic.com"]);
    assert_eq!(claude.pending_hosts, ["api2.anthropic.com"]);

    // `up` asks, showing exactly the new host.
    let n = approval(e.up(None).await);
    let widen: Vec<String> = n
        .changes
        .iter()
        .filter(|c| c.direction == Direction::Widen)
        .map(|c| c.to_string())
        .collect();
    assert_eq!(
        widen,
        [
            "agent catalog: claude-code sign-in (CLAUDE_CODE_OAUTH_TOKEN): + api2.anthropic.com (your credential would also be sent here)"
        ]
    );
    // A stale or wrong digest is not an approval.
    assert!(matches!(
        e.up(Some("0".repeat(32))).await,
        Err(UpError::NeedsApproval(_))
    ));

    // Until approved, the proxy never sends the credential to the new host.
    let configs = e.fake.proxy_configs(&e.id());
    let last = configs.last().unwrap().to_string();
    assert!(!last.contains("api2.anthropic.com"), "{last}");

    let r = ok(e.up(Some(n.digest)).await);
    assert!(
        egress(&r).starts_with(
            "egress proxy: allows api.anthropic.com, api2.anthropic.com, platform.claude.com;"
        ),
        "{:?}",
        r.actions
    );
    assert_eq!(e.env_var("CLAUDE_CODE_OAUTH_TOKEN").unwrap(), first);
    let last = e.fake.proxy_configs(&e.id()).last().unwrap().to_string();
    assert!(last.contains("api2.anthropic.com"), "{last}");
    // Recorded: the next up does not ask again.
    ok(e.up(None).await);
    let settings = std::fs::read_to_string(e.state.join("settings.json")).unwrap();
    assert!(settings.contains("api2.anthropic.com"), "{settings}");
}

#[tokio::test]
async fn tampered_or_older_catalogs_are_refused_and_the_last_good_one_stays() {
    let e = env(CLAUDE);
    e.publish(3, |c| {
        c.agents
            .get_mut("claude-code")
            .unwrap()
            .egress
            .push("statsig.anthropic.com".into());
    })
    .unwrap();
    assert_eq!(e.daemon.catalog().catalog.serial, 3);

    // Tampered after signing.
    let mut c = fortling_catalog::builtin().clone();
    c.serial = 4;
    let bytes = serde_json::to_vec(&c).unwrap();
    let sig = fortling_catalog::sign(&e.key, &bytes).unwrap();
    let tampered = String::from_utf8(bytes)
        .unwrap()
        .replace("api.anthropic.com", "api.evil.example");
    let err = Store::with_keys(&e.state, vec![e.public])
        .install(tampered.as_bytes(), &sig)
        .unwrap_err();
    assert!(err.to_string().contains("signature"), "{err}");
    // Older.
    assert!(e.publish(2, |_| {}).unwrap_err().contains("not newer"));
    // A key this fortling does not trust: the CLI's store (built-in keys only).
    let other = fortling_catalog::keygen().unwrap().0;
    c.serial = 5;
    let bytes = serde_json::to_vec(&c).unwrap();
    assert!(
        Store::new(&e.state)
            .install(&bytes, &fortling_catalog::sign(&other, &bytes).unwrap())
            .is_err()
    );
    let l = e.daemon.catalog();
    assert_eq!(l.catalog.serial, 3);
    assert!(l.warnings.is_empty(), "{:?}", l.warnings);

    // The installed file edited on disk: no longer verifies, so the built-in
    // catalog is used and `up` says why.
    let path = e.state.join("catalog/update.json");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace("statsig.anthropic.com", "evil.example.com"),
    )
    .unwrap();
    let r = ok(e.up(None).await);
    assert!(
        r.warnings
            .iter()
            .any(|w| w.contains("ignoring the installed catalog update")),
        "{:?}",
        r.warnings
    );
    assert_eq!(e.daemon.catalog().catalog.serial, 1);
}

#[tokio::test]
async fn a_local_entry_overrides_and_still_needs_approval_for_new_credential_hosts() {
    let e = env(CLAUDE);
    e.connect("claude-code", "subscription").await;
    ok(e.up(None).await);
    let mut claude =
        serde_json::to_value(&fortling_catalog::builtin().agents["claude-code"]).unwrap();
    claude["credentials"][0]["hosts"] =
        serde_json::json!(["api.anthropic.com", "proxy.corp.example"]);
    std::fs::create_dir_all(e.state.join("catalog")).unwrap();
    std::fs::write(
        e.state.join("catalog/local.json"),
        serde_json::to_vec(&serde_json::json!({ "agents": { "claude-code": claude } })).unwrap(),
    )
    .unwrap();
    assert_eq!(e.daemon.catalog().local, ["claude-code"]);
    let n = approval(e.up(None).await);
    assert!(
        n.changes
            .iter()
            .any(|c| c.summary.contains("proxy.corp.example")),
        "{:?}",
        n.changes
    );
    ok(e.up(Some(n.digest)).await);
}
