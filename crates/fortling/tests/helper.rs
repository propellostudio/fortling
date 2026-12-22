//! D66 against the fake driver: Start makes fortling's helper image (egress
//! proxy, preview relay) when a session needs it and it is missing, once.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling::helpers::{Arch, HelperImage};
use fortling_api::UpRequest;
use fortling_driver::Registry;
use fortling_driver_fake::{Call, FakeDriver};

// The fake engine says it runs amd64.
static BINARIES: &[Arch] = &[
    Arch {
        arch: "amd64",
        proxy: b"proxy",
        relay: b"relay",
    },
    Arch {
        arch: "arm64",
        proxy: b"proxy-arm",
        relay: b"relay-arm",
    },
];

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    repo: std::path::PathBuf,
    tag: String,
}

fn env(binaries: &'static [Arch]) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let fake = Arc::new(FakeDriver::default());
    let helper = HelperImage::from_binaries(binaries);
    let tag = helper.tag.clone();
    let mut reg = Registry::new();
    reg.register(fake.clone());
    let daemon = Daemon::new(
        Config {
            state_dir: tmp.path().join("state"),
            tick: Duration::from_secs(3600),
            home: None,
            proxy_image: tag.clone(),
            helper: Some(helper),
            secrets: Arc::new(fortling_secrets::MemoryStore::default()),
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
        repo,
        tag,
    }
}

impl Env {
    async fn up(&self, yaml: &str) -> Result<Vec<String>, String> {
        let spec = write_repo(&self.repo, yaml);
        let mut approve = None;
        loop {
            match self
                .daemon
                .up(UpRequest {
                    spec_path: spec.clone(),
                    profile: None,
                    approve: approve.take(),
                })
                .await
            {
                Ok(r) => return Ok(r.actions),
                Err(UpError::NeedsApproval(n)) => approve = Some(n.digest),
                Err(UpError::Invalid(e) | UpError::Failed(e)) => return Err(format!("{e:#}")),
            }
        }
    }
    fn helper_builds(&self) -> usize {
        self.fake
            .calls()
            .into_iter()
            .filter(|c| matches!(c, Call::BuildImage(t) if *t == self.tag))
            .count()
    }
}

// Previews are on unless turned off.
const OFFLINE: &str = "version: 1
agent: { name: custom, command: [bash] }
runtime: { driver: fake, image: alpine:3 }
preview: { ports: [] }
";

const ONLINE: &str = "version: 1
agent: { name: custom, command: [bash] }
runtime: { driver: fake, image: alpine:3 }
network: { egress: { allow: [registry.npmjs.org] } }
";

const PREVIEW: &str = "version: 1
agent: { name: custom, command: [bash] }
runtime: { driver: fake, image: alpine:3 }
preview: { ports: auto }
";

#[tokio::test]
async fn start_builds_the_helper_image_once_when_the_proxy_needs_it() {
    let e = env(BINARIES);
    let actions = e.up(ONLINE).await.unwrap();
    assert!(
        actions.contains(&format!("built helper image {}", e.tag)),
        "{actions:?}"
    );
    assert_eq!(e.helper_builds(), 1);
    // Present now: the next Start only checks.
    let actions = e.up(ONLINE).await.unwrap();
    assert!(
        !actions.iter().any(|a| a.contains("helper image")),
        "{actions:?}"
    );
    assert_eq!(e.helper_builds(), 1);
}

#[tokio::test]
async fn previews_alone_need_the_helper_image_too() {
    let e = env(BINARIES);
    e.up(PREVIEW).await.unwrap();
    assert_eq!(e.helper_builds(), 1);
}

#[tokio::test]
async fn a_sandbox_without_network_or_previews_needs_no_helper_image() {
    let e = env(BINARIES);
    e.up(OFFLINE).await.unwrap();
    assert_eq!(e.helper_builds(), 0);
}

#[tokio::test]
async fn binaries_for_another_arch_fail_start_with_the_reason() {
    static ARM_ONLY: &[Arch] = &[Arch {
        arch: "arm64",
        proxy: b"p",
        relay: b"r",
    }];
    let e = env(ARM_ONLY);
    let err = e.up(ONLINE).await.unwrap_err();
    assert!(err.contains("arm64 only") && err.contains("amd64"), "{err}");
    assert_eq!(e.helper_builds(), 0);
}
