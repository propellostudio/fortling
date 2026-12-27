//! Connect GitHub against the fake driver: the token is used only for the
//! repository agent.yaml names, after approval, and never enters the sandbox.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling_api::{GithubUpdate, UpRequest, UpResponse};
use fortling_driver::Registry;
use fortling_driver_fake::FakeDriver;
use fortling_secrets::MemoryStore;

const TOKEN: &str = "github_pat_fake_0123456789";

fn spec(repository: &str) -> String {
    format!(
        "version: 1\nagent: {{ name: custom, command: [sh] }}\nruntime: {{ driver: fake }}\ngithub: {{ repository: {repository} }}\n"
    )
}

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    spec: std::path::PathBuf,
}

fn env(yaml: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, yaml);
    let fake = Arc::new(FakeDriver::default());
    let mut reg = Registry::new();
    reg.register(fake.clone());
    let daemon = Daemon::new(
        Config {
            state_dir: tmp.path().join("state"),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: "fortling-proxy:test".into(),
            helper: None,
            secrets: Arc::new(MemoryStore::default()),
            test_upstream_roots_pem: None,
            catalog_keys: vec![],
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
    /// The digest `up` asks to be approved.
    async fn needs_approval(&self) -> String {
        match self.up(None).await {
            Err(UpError::NeedsApproval(n)) => {
                assert!(
                    n.changes.iter().any(|c| c.field == "github.repository"),
                    "{:?}",
                    n.changes
                );
                n.digest
            }
            _ => panic!("expected an approval request"),
        }
    }
    async fn connect(&self, repository: &str) {
        self.daemon
            .set_github(
                repository,
                GithubUpdate {
                    connected: true,
                    value: Some(TOKEN.into()),
                },
            )
            .await
            .unwrap();
    }
    fn sandbox_env(&self) -> std::collections::BTreeMap<String, String> {
        self.fake
            .sandbox_spec(&fortling_api::session_id(&self.spec))
            .unwrap()
            .env
    }
}

#[tokio::test]
async fn the_token_is_used_only_after_approval_and_stays_outside() {
    let e = env(&spec("octo/demo"));
    e.connect("octo/demo").await;
    let digest = e.needs_approval().await;
    assert!(e.up(Some(digest)).await.is_ok());

    let env = e.sandbox_env();
    assert!(env["GH_TOKEN"].starts_with("agp_placeholder_"), "{env:?}");
    assert!(env.values().all(|v| !v.contains(TOKEN)), "{env:?}");
    assert_eq!(env["GIT_CONFIG_COUNT"], "4");
    let image = e
        .fake
        .sandbox_spec(&fortling_api::session_id(&e.spec))
        .unwrap()
        .image;
    assert!(image.starts_with("fortling-gh:"), "{image}");

    // Another repository is another grant.
    write_repo(e.spec.parent().unwrap(), &spec("octo/other"));
    e.needs_approval().await;
}

#[tokio::test]
async fn without_a_connection_there_is_no_token() {
    let e = env(&spec("octo/demo"));
    e.connect("octo/other").await;
    let digest = e.needs_approval().await;
    assert!(e.up(Some(digest)).await.is_ok());
    assert!(!e.sandbox_env().contains_key("GH_TOKEN"));
}

#[tokio::test]
async fn bad_input_is_refused() {
    let e = env(&spec("octo/demo"));
    for repository in ["octo", "octo/..", "octo/a b", "../x"] {
        assert!(e.daemon.github(repository).await.is_err(), "{repository}");
    }
    let nothing_stored = GithubUpdate {
        connected: true,
        value: None,
    };
    assert!(
        e.daemon
            .set_github("octo/demo", nothing_stored)
            .await
            .is_err()
    );
}
