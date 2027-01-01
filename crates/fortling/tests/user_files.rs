//! D80 against the fake driver: when the user's files are copied, and what
//! reaches the sandbox.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use fortling::daemon::{Config, Daemon, UpError};
use fortling::user_files;
use fortling_api::files::{FilesUpdate, SharedFile, SharedKind};
use fortling_api::{UpRequest, UpResponse};
use fortling_driver::Registry;
use fortling_driver_fake::{Call, FakeDriver};

const SPEC: &str = "version: 1\nagent: { name: claude-code }\nruntime: { driver: fake }\n";

struct Env {
    _tmp: tempfile::TempDir,
    fake: Arc<FakeDriver>,
    daemon: Arc<Daemon>,
    spec: PathBuf,
    home: PathBuf,
    state: PathBuf,
}

fn env(yaml: &str) -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (repo, home, state) = (root.join("repo"), root.join("home"), root.join("state"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let spec = write_repo(&repo, yaml);
    let fake = Arc::new(FakeDriver::default());
    let mut reg = Registry::new();
    reg.register(fake.clone());
    let daemon = Daemon::new(
        Config {
            state_dir: state.clone(),
            tick: Duration::from_secs(3600),
            home: Some(home.clone()),
            proxy_image: "fortling-proxy:test".into(),
            helper: None,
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
        spec,
        home,
        state,
    }
}

impl Env {
    fn id(&self) -> String {
        fortling_api::session_id(&self.spec)
    }

    /// `up`, approving whatever the repo asks for.
    async fn up(&self) -> UpResponse {
        let mut approve = None;
        loop {
            let req = UpRequest {
                spec_path: self.spec.clone(),
                profile: None,
                approve: approve.take(),
            };
            match self.daemon.up(req).await {
                Ok(r) => return r,
                Err(UpError::NeedsApproval(n)) => approve = Some(n.digest),
                Err(UpError::Invalid(e) | UpError::Failed(e)) => panic!("{e:#}"),
            }
        }
    }

    fn file(&self, name: &str, text: &str) -> PathBuf {
        let p = self.home.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }

    async fn share(&self, path: &Path, kind: SharedKind) -> anyhow::Result<()> {
        let mut files: Vec<SharedFile> = self
            .daemon
            .files()
            .await?
            .entries
            .into_iter()
            .map(|e| e.entry)
            .collect();
        files.push(SharedFile {
            path: path.to_path_buf(),
            kind,
            include: Default::default(),
        });
        self.daemon.set_files(FilesUpdate { files }).await?;
        Ok(())
    }

    fn copy(&self, rel: &str) -> String {
        std::fs::read_to_string(user_files::dir(&self.state, &self.id()).join(rel)).unwrap()
    }

    fn mounted(&self, target: &str) -> bool {
        let spec = self.fake.spec(&self.id()).unwrap();
        spec.mounts.iter().any(|m| m.target == target && m.readonly)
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
async fn edits_apply_at_the_next_up_without_recreating() {
    let e = env(SPEC);
    let rules = e.file("rules.md", "first rule");
    let notes = e.file("notes.md", "one");
    e.share(&rules, SharedKind::Instructions).await.unwrap();
    e.share(&notes, SharedKind::Reference).await.unwrap();
    let r = e.up().await;
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    assert!(e.mounted("/mnt/ro/user"));
    assert!(e.mounted("/etc/claude-code/CLAUDE.md"));
    let note = e.copy("instructions.md");
    for part in ["Working in fortling", "/mnt/ro/user/notes.md", "first rule"] {
        assert!(note.contains(part), "{part}: {note}");
    }

    e.fake.clear_calls();
    std::fs::write(&rules, "second rule").unwrap();
    std::fs::write(&notes, "two").unwrap();
    assert_eq!(e.copy("files/notes.md"), "one");
    e.up().await;
    assert_eq!(e.copy("files/notes.md"), "two");
    assert!(e.copy("instructions.md").contains("second rule"));
    assert_eq!(e.creates(), 0);
}

#[tokio::test]
async fn gemini_imports_the_note_into_its_own_file() {
    let e = env(&SPEC.replace("claude-code", "gemini-cli"));
    e.up().await;
    assert!(e.mounted("/home/agent/.gemini/fortling.md"));
    assert!(!e.mounted("/home/agent/.gemini/GEMINI.md"));
    let imported = e.fake.exec_requests().iter().any(|(_, r)| {
        r.cmd.iter().any(|a| a == "@./fortling.md")
            && r.cmd.iter().any(|a| a == "/home/agent/.gemini/GEMINI.md")
    });
    assert!(imported);
}

#[tokio::test]
async fn background_work_does_not_copy_again() {
    let e = env(SPEC);
    let notes = e.file("notes.md", "one");
    e.share(&notes, SharedKind::Reference).await.unwrap();
    e.up().await;
    std::fs::write(&notes, "two").unwrap();
    e.fake.vanish(&e.id());
    e.daemon.tick().await;
    assert!(e.mounted("/mnt/ro/user"));
    assert_eq!(e.copy("files/notes.md"), "one");
}

#[tokio::test]
async fn a_session_without_copies_is_brought_back_without_them() {
    let e = env(SPEC);
    e.up().await;
    std::fs::remove_dir_all(user_files::dir(&e.state, &e.id())).unwrap();
    e.fake.vanish(&e.id());
    e.daemon.tick().await;
    assert!(!e.mounted("/mnt/ro/user"));
}

#[tokio::test]
async fn the_note_follows_the_allowed_hosts() {
    let wide = format!("{SPEC}network: {{ egress: {{ allow: [a.example, b.example] }} }}\n");
    let e = env(&wide);
    e.up().await;
    assert!(e.copy("instructions.md").contains("b.example"));
    e.fake.clear_calls();
    std::fs::write(&e.spec, wide.replace(", b.example", "")).unwrap();
    e.daemon.on_file_changed(&e.spec).await;
    let note = e.copy("instructions.md");
    assert!(note.contains("a.example"), "{note}");
    assert!(!note.contains("b.example"), "{note}");
    assert_eq!(e.creates(), 0);
}

#[tokio::test]
async fn a_missing_entry_does_not_stop_up() {
    let e = env(SPEC);
    let notes = e.file("notes.md", "one");
    e.share(&notes, SharedKind::Reference).await.unwrap();
    std::fs::remove_file(&notes).unwrap();
    let r = e.up().await;
    assert!(
        r.warnings.iter().any(|w| w.contains("not shared")),
        "{:?}",
        r.warnings
    );
    // It does not stop other changes to the list either.
    let other = e.file("other.md", "x");
    e.share(&other, SharedKind::Reference).await.unwrap();
}

#[tokio::test]
async fn refused_entries_are_not_saved() {
    let e = env(SPEC);
    let key = e.file(".ssh/config", "x");
    assert!(e.share(&key, SharedKind::Reference).await.is_err());
    assert!(e.daemon.files().await.unwrap().entries.is_empty());
}
