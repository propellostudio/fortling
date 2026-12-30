//! M5 against the fake driver: catalog images and agent CLI layers, agent
//! updates, per-repo volumes, and `--profile`.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling_api::{AgentCli, PendingReason, UpRequest, UpResponse};
use fortling_driver::Registry;
use fortling_driver_fake::{Call, FakeDriver};

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    state: std::path::PathBuf,
    spec: std::path::PathBuf,
}

fn env(yaml: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, yaml);
    let state = tmp.path().join("state");
    let fake = Arc::new(FakeDriver::default());
    Env {
        daemon: daemon(&state, fake.clone()),
        _tmp: tmp,
        fake,
        state,
        spec,
    }
}

fn daemon(state: &std::path::Path, fake: Arc<FakeDriver>) -> Arc<Daemon> {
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
    fn id(&self) -> String {
        fortling_api::session_id(&self.spec)
    }
    fn edit(&self, yaml: &str) {
        std::fs::write(&self.spec, yaml).unwrap();
    }
    /// `up`, approving whatever it asks for (these tests are not about approval).
    async fn up_with(&self, profile: Option<&str>) -> Result<UpResponse, String> {
        let mut approve = None;
        loop {
            match self
                .daemon
                .up(UpRequest {
                    spec_path: self.spec.clone(),
                    profile: profile.map(String::from),
                    approve: approve.take(),
                })
                .await
            {
                Ok(r) => return Ok(r),
                Err(UpError::NeedsApproval(n)) => approve = Some(n.digest),
                Err(UpError::Invalid(e) | UpError::Failed(e)) => return Err(format!("{e:#}")),
            }
        }
    }
    async fn up(&self) -> UpResponse {
        self.up_with(None).await.unwrap()
    }
    fn builds(&self) -> Vec<String> {
        self.fake
            .calls()
            .into_iter()
            .filter_map(|c| match c {
                Call::BuildImage(t) => Some(t),
                _ => None,
            })
            .collect()
    }
    fn image(&self) -> String {
        self.fake.sandbox_spec(&self.id()).unwrap().image
    }
}

const SPEC: &str = "version: 1\nagent: { name: claude-code }\nruntime: { driver: fake }\n";

#[tokio::test]
async fn first_up_builds_the_catalog_image_and_agent_layer_once() {
    let e = env(SPEC);
    let r = e.up().await;
    assert_eq!(
        &r.actions[..2],
        [
            "built image base/node-24",
            "installed claude-code 1.0.0 on base/node-24"
        ]
    );
    let builds = e.builds();
    assert_eq!(builds.len(), 2);
    assert!(
        builds[0].starts_with("fortling-base-node-24:"),
        "{builds:?}"
    );
    assert!(
        builds[1].starts_with("fortling-agent-claude-code:1.0.0-node-24-"),
        "{builds:?}"
    );
    // The latest version came from npm, asked in the catalog image.
    assert!(e.fake.calls().iter().any(|c| matches!(
        c,
        Call::RunTool(img, cmd) if img == &builds[0]
            && cmd == &["npm", "view", "@anthropic-ai/claude-code", "version"]
    )));
    let spec = e.fake.sandbox_spec(&e.id()).unwrap();
    assert_eq!(spec.image, builds[1]);
    assert!(spec.local_image, "never pulled");
    assert_eq!(r.session.agent, "claude-code");
    assert_eq!(r.session.agent_version.as_deref(), Some("1.0.0"));

    // Again, and from a restarted daemon: nothing is rebuilt or re-resolved.
    e.up().await;
    let d2 = daemon(&e.state, e.fake.clone());
    d2.up(UpRequest {
        spec_path: e.spec.clone(),
        profile: None,
        approve: None,
    })
    .await
    .ok()
    .unwrap();
    assert_eq!(e.builds().len(), 2);
    let npm_views = e
        .fake
        .calls()
        .iter()
        .filter(|c| matches!(c, Call::RunTool(..)))
        .count();
    assert_eq!(npm_views, 1, "the installed version is remembered");
}

#[tokio::test]
async fn pinned_versions_and_other_bases() {
    let e = env(
        "version: 1\nagent: { name: codex, version: 0.9.1 }\nruntime: { driver: fake, image: base/python-3.13 }\n",
    );
    let r = e.up().await;
    assert_eq!(r.session.agent_version.as_deref(), Some("0.9.1"));
    assert!(
        e.image()
            .starts_with("fortling-agent-codex:0.9.1-python-3.13-"),
        "{}",
        e.image()
    );
    assert!(
        !e.fake
            .calls()
            .iter()
            .any(|c| matches!(c, Call::RunTool(..))),
        "a pinned version needs no lookup"
    );
    let req = &e.fake.images()[&e.image()];
    assert!(
        req.dockerfile.contains("@openai/codex@0.9.1"),
        "{}",
        req.dockerfile
    );

    // Custom agents get the plain catalog image, and any other image as it is.
    let e = env(
        "version: 1\nagent: { name: custom, command: [bash] }\nruntime: { driver: fake, image: base/go-1.25 }\n",
    );
    let r = e.up().await;
    assert!(
        e.image().starts_with("fortling-base-go-1.25:"),
        "{}",
        e.image()
    );
    assert_eq!(r.session.agent_version, None);
    let e = env(
        "version: 1\nagent: { name: custom, command: [bash] }\nruntime: { driver: fake, image: ghcr.io/me/dev:1 }\n",
    );
    e.up().await;
    assert_eq!(e.image(), "ghcr.io/me/dev:1");
    assert!(!e.fake.sandbox_spec(&e.id()).unwrap().local_image);
    assert!(e.builds().is_empty());
}

const OWN_IMAGE: &str = "version: 1\nagent: { name: claude-code }\nruntime: { driver: fake, image: 'ghcr.io/me/dev:1' }\n";

#[tokio::test]
async fn an_image_without_the_agent_cli_gets_it_added() {
    let e = env(OWN_IMAGE);
    let r = e.up().await;
    assert_eq!(r.session.agent_cli, Some(AgentCli::Installed));
    assert_eq!(r.session.agent_version.as_deref(), Some("1.0.0"));
    assert!(e.image().starts_with("fortling-custom-claude-code:1.0.0-"));
    assert!(e.fake.sandbox_spec(&e.id()).unwrap().local_image);
    let added = "installed claude-code 1.0.0 on ghcr.io/me/dev:1";
    assert!(r.actions.iter().any(|a| a == added), "{:?}", r.actions);

    // A newer image under the same name is built on again.
    let first = e.image();
    e.fake.set_image_id("ghcr.io/me/dev:1", "sha256:newer");
    e.up().await;
    assert_ne!(e.image(), first);
}

#[tokio::test]
async fn up_fails_if_the_cli_cannot_be_added() {
    let e = env(OWN_IMAGE);
    e.fake.fail_builds("fortling-custom-");
    let err = e.up_with(None).await.unwrap_err();
    assert!(err.contains("could not add claude-code"), "{err}");
    assert!(err.contains("base/node-24"), "{err}");
    assert!(e.fake.sandbox_spec(&e.id()).is_none());
}

#[tokio::test]
async fn a_command_the_image_lacks_is_reported() {
    let e = env(&OWN_IMAGE.replace("claude-code }", "claude-code, command: [./agent.sh] }"));
    let r = e.up().await;
    assert!(
        r.warnings
            .iter()
            .any(|w| w.contains("'./agent.sh' was not found")),
        "{:?}",
        r.warnings
    );
}

#[tokio::test]
async fn an_image_with_its_own_agent_cli_shows_its_version() {
    let e = env(OWN_IMAGE);
    e.fake.set_cli("claude", "2.1.4 (Claude Code)\n");
    e.up().await;
    // Also after a daemon restart.
    let s = daemon(&e.state, e.fake.clone())
        .status(&e.id())
        .await
        .unwrap();
    assert_eq!(s.agent_cli, Some(AgentCli::Image));
    assert_eq!(s.agent_version.as_deref(), Some("2.1.4"));

    // Another command's version is not the agent's.
    let e = env(&OWN_IMAGE.replace("claude-code }", "claude-code, command: [./agent.sh] }"));
    e.fake.set_cli("claude", "2.1.4 (Claude Code)\n");
    e.fake.set_cli("./agent.sh", "9.9.9\n");
    let r = e.up().await;
    assert_eq!(r.session.agent_cli, Some(AgentCli::Image));
    assert_eq!(r.session.agent_version, None);
}

#[tokio::test]
async fn custom_agents_are_not_checked() {
    let e = env(&OWN_IMAGE.replace("claude-code }", "custom, command: [bash] }"));
    let r = e.up().await;
    assert_eq!(r.session.agent_cli, None);
    assert!(
        !r.warnings.iter().any(|w| w.contains("was not found")),
        "{:?}",
        r.warnings
    );
}

#[tokio::test]
async fn versions_must_be_exact() {
    for v in ["latest", "^2.1.0", "2.1", "\"2.1.4 && curl evil\""] {
        let e = env(&format!(
            "version: 1\nagent: {{ name: claude-code, version: {v} }}\nruntime: {{ driver: fake }}\n"
        ));
        assert!(e.up_with(None).await.is_err(), "{v}");
        assert!(e.builds().is_empty(), "{v}");
    }
    let e = env(
        "version: 1\nagent: { name: custom, command: [sh], version: 1.0.0 }\nruntime: { driver: fake }\n",
    );
    let err = e.up_with(None).await.unwrap_err();
    assert!(err.contains("not 'custom'"), "{err}");
}

#[tokio::test]
async fn updates_apply_at_the_next_up() {
    let e = env(SPEC);
    e.up().await;
    let old = e.image();
    e.fake
        .set_tool_output("npm view @anthropic-ai/claude-code version", "1.1.0\n");
    let latest = e.daemon.agents(true).await.unwrap();
    let claude = latest.iter().find(|a| a.name == "claude-code").unwrap();
    assert_eq!(claude.current.as_deref(), Some("1.0.0"));
    assert_eq!(claude.latest.as_deref(), Some("1.1.0"));

    let u = e.daemon.update_agent("claude-code", None).await.unwrap();
    assert_eq!(u.agent.current.as_deref(), Some("1.1.0"));
    assert_eq!(u.actions, ["installed claude-code 1.1.0 on base/node-24"]);
    // The running session is untouched until `up`.
    assert_eq!(e.image(), old);
    let s = e.daemon.status(&e.id()).await.unwrap();
    assert_eq!(s.agent_version.as_deref(), Some("1.0.0"));

    let r = e.up().await;
    assert_eq!(r.session.agent_version.as_deref(), Some("1.1.0"));
    assert!(e.image().starts_with("fortling-agent-claude-code:1.1.0-"));
    assert!(
        r.actions.iter().any(|a| a.starts_with("recreated sandbox")),
        "{:?}",
        r.actions
    );
    assert!(
        !r.actions.iter().any(|a| a.starts_with("installed")),
        "already built"
    );

    // Explicit versions, and bad input.
    let u = e
        .daemon
        .update_agent("claude-code", Some("0.9.0".into()))
        .await
        .unwrap();
    assert_eq!(u.agent.current.as_deref(), Some("0.9.0"));
    assert!(
        e.daemon
            .update_agent("claude-code", Some("latest".into()))
            .await
            .is_err()
    );
    assert!(e.daemon.update_agent("rm -rf", None).await.is_err());
}

#[tokio::test]
async fn editing_the_agent_version_waits_for_up() {
    let e = env(SPEC);
    e.up().await;
    let builds = e.builds().len();
    e.edit("version: 1\nagent: { name: claude-code, version: 1.2.3 }\nruntime: { driver: fake }\n");
    e.daemon.on_file_changed(&e.spec).await;
    assert_eq!(e.builds().len(), builds, "no build from a file edit");
    let s = e.daemon.status(&e.id()).await.unwrap();
    assert_eq!(s.pending.unwrap().reason, PendingReason::NeedsRestart);
    let r = e.up().await;
    assert_eq!(r.session.agent_version.as_deref(), Some("1.2.3"));
}

#[tokio::test]
async fn home_and_caches_live_in_per_repo_volumes() {
    let e = env(SPEC);
    e.up().await;
    let id = e.id();
    let spec = e.fake.sandbox_spec(&id).unwrap();
    let vols: Vec<(String, String)> = spec
        .volumes
        .iter()
        .map(|v| (v.name.clone(), v.target.clone()))
        .collect();
    assert_eq!(
        vols,
        [
            (format!("{id}-home"), "/home/agent".to_string()),
            (format!("{id}-cache"), "/var/cache/fortling".to_string())
        ]
    );
    assert!(!spec.tmpfs.iter().any(|t| t.target == "/home/agent"));
    assert_eq!(spec.env["npm_config_cache"], "/var/cache/fortling/npm");
    assert_eq!(spec.env["PIP_CACHE_DIR"], "/var/cache/fortling/pip");
    assert_eq!(spec.env["GOMODCACHE"], "/var/cache/fortling/go/mod");

    // Another repo gets its own.
    let other = env(SPEC);
    other.up().await;
    let theirs = other.fake.sandbox_spec(&other.id()).unwrap().volumes;
    assert!(theirs.iter().all(|v| v.name.starts_with(&other.id())));
    assert_ne!(other.id(), id);

    // `down` keeps them; `down --purge` removes them.
    assert_eq!(e.daemon.down_with(&id, false).await.unwrap(), Some(vec![]));
    assert_eq!(e.fake.volumes().len(), 2);
    e.up().await;
    let mut removed = e.daemon.down_with(&id, true).await.unwrap().unwrap();
    removed.sort();
    assert_eq!(removed, [format!("{id}-cache"), format!("{id}-home")]);
    assert!(e.fake.volumes().is_empty());
}

#[tokio::test]
async fn profile_ci_applies_the_stricter_egress_list() {
    let e = env(
        "version: 1\nruntime: { driver: fake }\nnetwork:\n  egress:\n    allow: [registry.npmjs.org, github.com, api.anthropic.com]\nprofiles:\n  ci:\n    network:\n      egress:\n        allow: [registry.npmjs.org]\n",
    );
    let r = e.up_with(None).await.unwrap();
    assert!(
        r.actions
            .iter()
            .any(|a| a == "egress proxy: allows registry.npmjs.org, github.com, api.anthropic.com"),
        "{:?}",
        r.actions
    );
    let r = e.up_with(Some("ci")).await.unwrap();
    assert!(
        r.actions
            .iter()
            .any(|a| a == "egress proxy: allows registry.npmjs.org"),
        "{:?}",
        r.actions
    );
    assert_eq!(r.session.profile.as_deref(), Some("ci"));
    assert!(e.up_with(Some("nope")).await.is_err());
}
