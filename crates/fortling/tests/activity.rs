//! M6 against the fake driver: the session log gets every category (commands
//! from `fortling exec`, the agent and the sandbox's shells; workspace file
//! changes; network requests allowed and blocked; secret use), and "allow this
//! host" is a one-line edit of agent.yaml that applies after approval.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling_api::{UpRequest, UpResponse, exec};
use fortling_driver::Registry;
use fortling_driver_fake::FakeDriver;
use fortling_secrets::{MemoryStore, SecretStore, SecretValue};
use serde_json::Value;

const SPEC: &str = "version: 1
agent: { name: claude-code, command: [claude], version: 1.0.0 }
runtime: { driver: fake }
network:
  egress:
    # registries the project needs
    allow:
      - api.anthropic.com
      - registry.npmjs.org
secrets:
  ANTHROPIC_API_KEY:
    from: keychain://fortling/anthropic-api-key
    hosts: [api.anthropic.com]
";

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    repo: std::path::PathBuf,
    spec: std::path::PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let spec = write_repo(&repo, SPEC);
    let fake = Arc::new(FakeDriver::default());
    let store = Arc::new(MemoryStore::default());
    store
        .set(
            &"keychain://fortling/anthropic-api-key".parse().unwrap(),
            &SecretValue::new("sk-ant-REAL"),
        )
        .unwrap();
    let mut reg = Registry::new();
    reg.register(fake.clone());
    let daemon = Daemon::new(
        Config {
            state_dir: tmp.path().join("state"),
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
    .unwrap();
    Env {
        _tmp: tmp,
        fake,
        daemon,
        repo: repo.canonicalize().unwrap(),
        spec,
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
    async fn up_yes(&self) -> UpResponse {
        match self.up(None).await {
            Ok(r) => r,
            Err(UpError::NeedsApproval(n)) => match self.up(Some(n.digest)).await {
                Ok(r) => r,
                Err(UpError::NeedsApproval(_)) => panic!("approval loop"),
                Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
            },
            Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
        }
    }
    /// Entries of `category`, waiting up to 5 s for at least `n`.
    async fn wait_for(&self, category: &str, n: usize) -> Vec<Value> {
        let mut got = vec![];
        for _ in 0..250 {
            got = self.daemon.log(&self.id(), 1000, Some(category)).unwrap();
            if got.len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        got
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_shows_each_category() {
    let e = env();
    e.up_yes().await;
    let id = e.id();

    // Commands: `fortling exec` (seen by the daemon) ...
    let s = e
        .daemon
        .exec(
            &id,
            exec::Start {
                cmd: vec!["echo".into(), "hello world".into()],
                tty: false,
                size: None,
                stdin: false,
            },
        )
        .await
        .unwrap();
    drop(s);
    // ... the agent starting ...
    let a = e.daemon.attach_agent(&id, None).await.unwrap();
    drop(a);
    // ... and what the agent's shells ran, collected from inside the sandbox.
    e.fake
        .note_command(&id, "/workspace", "npm test -- --watch=false");
    e.fake.note_command(&id, "/workspace/app", "git status");
    e.daemon.collect_activity().await;
    e.daemon.collect_activity().await; // nothing new: no duplicates

    let cmds = e.wait_for("command", 5).await;
    let line = |c: &Value| {
        format!(
            "{} {} {}{}",
            c["source"].as_str().unwrap(),
            c["via"].as_str().unwrap(),
            c["cmd"].as_str().unwrap(),
            c.get("event")
                .map(|v| format!(" ({})", v.as_str().unwrap()))
                .unwrap_or_default()
        )
    };
    let lines: Vec<String> = cmds.iter().map(line).collect();
    assert_eq!(lines[0], "fortling exec echo 'hello world'");
    assert_eq!(lines[1], "fortling agent claude (started)");
    // The fake agent exits at once (no `claude` in it): logged with its code.
    let exited = cmds
        .iter()
        .find(|c| c["event"] == "exited")
        .expect("exit logged");
    assert_eq!(exited["exit"], 127);
    let shell: Vec<&String> = lines.iter().filter(|l| l.starts_with("sandbox")).collect();
    assert_eq!(
        shell,
        [
            "sandbox shell npm test -- --watch=false",
            "sandbox shell git status"
        ]
    );
    let git = cmds.iter().find(|c| c["cmd"] == "git status").unwrap();
    assert_eq!(git["cwd"], "/workspace/app");

    // File changes in the workspace (on the host); .git is not logged.
    std::fs::write(e.repo.join("notes.md"), "draft\n").unwrap();
    std::fs::write(e.repo.join("README.md"), "changed\n").unwrap();
    std::fs::write(e.repo.join(".git/config"), "[core]\n#x\n").unwrap();
    let files = e.wait_for("file", 2).await;
    let mut seen: Vec<(String, String)> = files
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap().into(),
                f["op"].as_str().unwrap().into(),
            )
        })
        .collect();
    seen.sort();
    seen.dedup_by(|a, b| a.0 == b.0);
    assert_eq!(
        seen.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(),
        ["README.md", "notes.md"],
        "{files:?}"
    );
    assert!(files.iter().all(|f| f["source"] == "workspace"));

    // Network requests, allowed and blocked, and secret use (name, never value).
    assert!(e.fake.proxy_emit(
        &id,
        r#"{"type":"event","kind":"dns","name":"github.com","qtype":"A","allowed":false,"rule":"network.egress.default: deny (no allow rule matches)"}"#
    ));
    assert!(e.fake.proxy_emit(
        &id,
        r#"{"type":"event","kind":"http","host":"api.anthropic.com","method":"POST","path":"/v1/messages","allowed":true,"rule":"network.egress.allow: api.anthropic.com","status":200,"secrets":["ANTHROPIC_API_KEY"]}"#
    ));
    let blocked = e.wait_for("blocked", 1).await;
    assert_eq!(blocked[0]["name"], "github.com");
    assert!(
        blocked[0]["rule"]
            .as_str()
            .unwrap()
            .contains("default: deny")
    );
    let secret = e.wait_for("secret", 1).await;
    assert_eq!(secret[0]["host"], "api.anthropic.com");
    assert_eq!(
        secret[0]["secrets"],
        serde_json::json!(["ANTHROPIC_API_KEY"])
    );
    assert_eq!(e.wait_for("network", 2).await.len(), 2);

    let raw =
        std::fs::read_to_string(e._tmp.path().join(format!("state/logs/{id}.jsonl"))).unwrap();
    assert!(!raw.contains("sk-ant-REAL"), "no secret value in the log");
}

#[tokio::test(flavor = "multi_thread")]
async fn allow_this_host_is_a_one_line_change_applied_after_approval() {
    let e = env();
    e.up_yes().await;
    let text = std::fs::read_to_string(&e.spec).unwrap();
    let after = fortling_spec::edit::allow_host(&text, "github.com", None).unwrap();
    let diff: Vec<String> = fortling_spec::edit::diff(&text, &after, 0)
        .into_iter()
        .map(|d| format!("{}{}", d.op, d.text))
        .collect();
    assert_eq!(diff, ["+      - github.com"]);
    assert!(after.contains("# registries the project needs"));
    fortling_client::spec_file::write_if_unchanged(&e.spec, &text, &after).unwrap();

    // Widening: held until approved at `up`, then applied in place.
    let n = match e.up(None).await {
        Err(UpError::NeedsApproval(n)) => n,
        Ok(_) => panic!("applied without approval"),
        Err(UpError::Invalid(err) | UpError::Failed(err)) => panic!("{err:#}"),
    };
    let widen: Vec<String> = n
        .changes
        .iter()
        .filter(|c| c.direction == fortling_policy::Direction::Widen)
        .map(|c| c.to_string())
        .collect();
    assert_eq!(widen, ["network.egress.allow: + github.com"]);
    let r = e
        .up(Some(n.digest))
        .await
        .unwrap_or_else(|_| panic!("approved up failed"));
    assert!(
        r.actions
            .iter()
            .any(|a| a.contains("allows api.anthropic.com, registry.npmjs.org, github.com")),
        "{:?}",
        r.actions
    );
    let cfg = e.fake.proxy_configs(&e.id()).pop().unwrap();
    assert!(
        cfg["egress"]["allow"].to_string().contains("github.com"),
        "{cfg}"
    );
}
