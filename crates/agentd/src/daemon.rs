//! The daemon core: sessions, reconcile, approval, timeouts, file watching.
//!
//! Transport-free so tests can drive it directly; `server.rs` puts it on the
//! Unix socket.
//!
//! **Desired state** is the resolved agent.yaml. **Applied** is the last spec the
//! daemon acted on, persisted per session (like Kubernetes' last-applied
//! configuration: status, not configuration). **Actual** is whatever the driver
//! reports. Reconcile moves actual toward applied. A new spec becomes applied
//! when `agentd up` (with approval, if it widens access) or the file watcher
//! accepts it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agentd_api::{
    NeedsApproval, Pending, PendingReason, Phase, SessionStatus, UpRequest, UpResponse, exec,
};
use agentd_driver::{
    ExecRequest, ExecSession, LABEL_SPEC_DIGEST, Registry, SandboxDriver, SandboxInfo, SandboxState,
};
use agentd_policy::{Change, Direction};
use agentd_spec::ResolvedSpec;
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::sandbox::{self, Desired, HostContext};

pub struct Config {
    pub state_dir: PathBuf,
    /// How often to check timeouts and drift.
    pub tick: Duration,
    pub home: Option<PathBuf>,
}

/// What the daemon persists per session.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    id: String,
    spec_path: PathBuf,
    profile: Option<String>,
    driver: String,
    applied: ResolvedSpec,
    /// Whether the session should be running (false after `stop`).
    desired_running: bool,
    /// Stopped by the daemon because the timeout elapsed.
    expired: bool,
}

struct Session {
    record: Record,
    pending: Option<Pending>,
    last_error: Option<String>,
    warnings: Vec<String>,
}

pub enum UpError {
    NeedsApproval(NeedsApproval),
    /// The request or the spec is wrong (400).
    Invalid(anyhow::Error),
    /// The runtime or the daemon failed (500).
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for UpError {
    fn from(e: anyhow::Error) -> Self {
        UpError::Failed(e)
    }
}

pub struct Daemon {
    cfg: Config,
    registry: Registry,
    sessions: Mutex<BTreeMap<String, Session>>,
    watcher: StdMutex<Option<notify::RecommendedWatcher>>,
}

/// Digest of a resolved spec, used to bind an approval to exactly what was shown.
pub fn spec_digest(spec: &ResolvedSpec, profile: Option<&str>) -> String {
    let json = serde_json::to_vec(&(spec, profile)).expect("spec serializes");
    Sha256::digest(&json)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Daemon {
    /// Create the daemon and load persisted sessions.
    pub fn new(cfg: Config, registry: Registry) -> Result<Arc<Self>> {
        std::fs::create_dir_all(cfg.state_dir.join("sessions"))
            .with_context(|| format!("creating {}", cfg.state_dir.display()))?;
        let mut sessions = BTreeMap::new();
        for entry in std::fs::read_dir(cfg.state_dir.join("sessions"))? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                match std::fs::read(&path)
                    .map_err(anyhow::Error::from)
                    .and_then(|b| serde_json::from_slice::<Record>(&b).map_err(anyhow::Error::from))
                {
                    Ok(record) => {
                        sessions.insert(
                            record.id.clone(),
                            Session {
                                record,
                                pending: None,
                                last_error: None,
                                warnings: vec![],
                            },
                        );
                    }
                    Err(e) => {
                        tracing::warn!(path = %path.display(), "ignoring unreadable session record: {e:#}")
                    }
                }
            }
        }
        Ok(Arc::new(Self {
            cfg,
            registry,
            sessions: Mutex::new(sessions),
            watcher: StdMutex::new(None),
        }))
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Start the background loops: file watcher and the timeout/drift ticker.
    pub fn spawn_background(self: &Arc<Self>) -> Result<()> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res {
                for p in ev.paths {
                    let _ = tx.send(p);
                }
            }
        })?;
        *self.watcher.lock().unwrap() = Some(watcher);
        let dirs: Vec<PathBuf> = {
            let s = self.sessions.try_lock().expect("no contention at startup");
            s.values()
                .filter_map(|s| s.record.spec_path.parent().map(Path::to_path_buf))
                .collect()
        };
        for d in dirs {
            self.watch_dir(&d);
        }

        let me = self.clone();
        tokio::spawn(async move {
            while let Some(first) = rx.recv().await {
                // Editors write in bursts (temp file, rename, chmod): debounce.
                tokio::time::sleep(Duration::from_millis(200)).await;
                let mut paths = vec![first];
                while let Ok(p) = rx.try_recv() {
                    paths.push(p);
                }
                paths.sort();
                paths.dedup();
                for p in paths {
                    me.on_file_changed(&p).await;
                }
            }
        });

        let me = self.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(me.cfg.tick);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                iv.tick().await;
                me.tick().await;
            }
        });
        Ok(())
    }

    fn watch_dir(&self, dir: &Path) {
        use notify::Watcher;
        if let Some(w) = self.watcher.lock().unwrap().as_mut()
            && let Err(e) = w.watch(dir, notify::RecursiveMode::NonRecursive)
        {
            tracing::warn!(dir = %dir.display(), "cannot watch: {e}");
        }
    }

    fn driver(&self, name: &str) -> Result<Arc<dyn SandboxDriver>> {
        self.registry.get(name).ok_or_else(|| {
            anyhow!(
                "unknown runtime.driver '{name}' (available: {})",
                self.registry.names().join(", ")
            )
        })
    }

    async fn host_context(&self, driver: &dyn SandboxDriver) -> Result<HostContext> {
        let caps = driver
            .capabilities()
            .await
            .context("querying driver capabilities")?;
        Ok(HostContext {
            home: self.cfg.home.clone(),
            user: sandbox::sandbox_user(),
            available: caps.isolation,
            extra_denied: vec![self.cfg.state_dir.clone()],
        })
    }

    fn save(&self, r: &Record) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = self
            .cfg
            .state_dir
            .join("sessions")
            .join(format!("{}.json", r.id));
        let tmp = path.with_extension("json.tmp");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(r)?)?;
        f.sync_all()?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    fn forget(&self, id: &str) {
        let _ = std::fs::remove_file(
            self.cfg
                .state_dir
                .join("sessions")
                .join(format!("{id}.json")),
        );
    }

    /// `agentd up`.
    pub async fn up(&self, req: UpRequest) -> Result<UpResponse, UpError> {
        let spec_path = req
            .spec_path
            .canonicalize()
            .with_context(|| format!("{}", req.spec_path.display()))
            .map_err(UpError::Invalid)?;
        let text = std::fs::read_to_string(&spec_path)
            .with_context(|| format!("reading {}", spec_path.display()))
            .map_err(UpError::Invalid)?;
        let (_, spec, spec_warnings) = agentd_spec::resolve(&text, req.profile.as_deref())
            .map_err(|e| UpError::Invalid(anyhow!(e)))?;
        let id = agentd_api::session_id(&spec_path);

        let mut sessions = self.sessions.lock().await;
        let existing = sessions.get(&id).map(|s| s.record.clone());
        let applied = existing
            .as_ref()
            .map(|r| r.applied.clone())
            .unwrap_or_else(agentd_policy::baseline);
        let changes = agentd_policy::diff(&applied, &spec);
        let digest = spec_digest(&spec, req.profile.as_deref());
        if agentd_policy::needs_approval(&changes)
            && req.approve.as_deref() != Some(digest.as_str())
        {
            return Err(UpError::NeedsApproval(NeedsApproval {
                session: id,
                changes,
                digest,
            }));
        }

        let driver = self
            .driver(&spec.runtime.driver)
            .map_err(UpError::Invalid)?;
        // Switching drivers: remove the sandbox from the old one first.
        if let Some(old) = &existing
            && old.driver != spec.runtime.driver
            && let Ok(old_driver) = self.driver(&old.driver)
        {
            old_driver.destroy(&id).await.map_err(anyhow::Error::from)?;
        }
        let host = self.host_context(driver.as_ref()).await?;
        let desired = sandbox::build(&id, &spec_path, &spec, &host).map_err(UpError::Invalid)?;
        let actions = apply(driver.as_ref(), &desired).await?;

        let record = Record {
            id: id.clone(),
            spec_path: spec_path.clone(),
            profile: req.profile.clone(),
            driver: spec.runtime.driver.clone(),
            applied: spec,
            desired_running: true,
            expired: false,
        };
        self.save(&record)?;
        let mut warnings = spec_warnings;
        warnings.extend(desired.warnings);
        sessions.insert(
            id.clone(),
            Session {
                record,
                pending: None,
                last_error: None,
                warnings: warnings.clone(),
            },
        );
        if let Some(dir) = spec_path.parent() {
            self.watch_dir(dir);
        }
        let status = self
            .status_of(sessions.get(&id).expect("just inserted"))
            .await;
        Ok(UpResponse {
            session: status,
            actions,
            warnings,
        })
    }

    pub async fn list(&self) -> Vec<SessionStatus> {
        let sessions = self.sessions.lock().await;
        let mut out = vec![];
        for s in sessions.values() {
            out.push(self.status_of(s).await);
        }
        out
    }

    pub async fn status(&self, id: &str) -> Option<SessionStatus> {
        let sessions = self.sessions.lock().await;
        match sessions.get(id) {
            Some(s) => Some(self.status_of(s).await),
            None => None,
        }
    }

    pub async fn stop(&self, id: &str) -> Result<Option<SessionStatus>> {
        let mut sessions = self.sessions.lock().await;
        let Some(s) = sessions.get_mut(id) else {
            return Ok(None);
        };
        self.driver(&s.record.driver)?.stop(id).await?;
        s.record.desired_running = false;
        self.save(&s.record)?;
        Ok(Some(self.status_of(s).await))
    }

    /// Destroy the sandbox and forget the session. Returns false if unknown.
    pub async fn down(&self, id: &str) -> Result<bool> {
        let mut sessions = self.sessions.lock().await;
        let Some(s) = sessions.get(id) else {
            return Ok(false);
        };
        self.driver(&s.record.driver)?.destroy(id).await?;
        sessions.remove(id);
        self.forget(id);
        Ok(true)
    }

    pub async fn exec(&self, id: &str, start: exec::Start) -> Result<ExecSession> {
        let driver = {
            let sessions = self.sessions.lock().await;
            let s = sessions
                .get(id)
                .ok_or_else(|| anyhow!("no session '{id}'"))?;
            self.driver(&s.record.driver)?
        };
        if start.cmd.is_empty() {
            bail!("empty command");
        }
        let req = ExecRequest {
            cmd: start.cmd,
            tty: start.tty,
            size: start.size,
            env: BTreeMap::from([(
                "TERM".into(),
                if start.tty { "xterm-256color" } else { "dumb" }.into(),
            )]),
            workdir: None,
            stdin: start.stdin,
        };
        Ok(driver.exec(id, req).await?)
    }

    async fn status_of(&self, s: &Session) -> SessionStatus {
        let r = &s.record;
        let mut last_error = s.last_error.clone();
        let info = match self.driver(&r.driver) {
            Ok(d) => d.inspect(&r.id).await.unwrap_or_else(|e| {
                last_error.get_or_insert(e.to_string());
                None
            }),
            Err(e) => {
                last_error.get_or_insert(e.to_string());
                None
            }
        };
        let timeout_secs = r
            .applied
            .runtime
            .resources
            .timeout_duration()
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let phase = match &info {
            None => Phase::Missing,
            Some(_) if r.expired => Phase::Expired,
            Some(i) if i.state == SandboxState::Running => Phase::Running,
            Some(i) if matches!(i.state, SandboxState::Stopped | SandboxState::Created) => {
                Phase::Stopped
            }
            Some(_) => Phase::Unknown,
        };
        let started_at = info.as_ref().and_then(|i| i.started_at).map(unix);
        SessionStatus {
            id: r.id.clone(),
            spec_path: r.spec_path.clone(),
            profile: r.profile.clone(),
            driver: r.driver.clone(),
            phase,
            sandbox_id: info.as_ref().map(|i| i.id.clone()),
            image: info
                .as_ref()
                .map(|i| i.image.clone())
                .unwrap_or_else(|| r.applied.runtime.image.clone()),
            isolation: info
                .as_ref()
                .map(|i| i.isolation.to_string())
                .unwrap_or_else(|| format!("{:?}", r.applied.runtime.isolation).to_lowercase()),
            cpus: info
                .as_ref()
                .map(|i| i.resources.cpus)
                .unwrap_or(r.applied.runtime.resources.cpus),
            memory_bytes: info.as_ref().map(|i| i.resources.memory_bytes).unwrap_or(0),
            timeout_secs,
            started_at,
            expires_at: if phase == Phase::Running {
                started_at.map(|t| t + timeout_secs)
            } else {
                None
            },
            pending: s.pending.clone(),
            last_error,
            warnings: s.warnings.clone(),
        }
    }

    /// One pass of the timeout and drift loop.
    pub async fn tick(&self) {
        let mut sessions = self.sessions.lock().await;
        for s in sessions.values_mut() {
            if let Err(e) = self.tick_one(s).await {
                tracing::warn!(session = %s.record.id, "reconcile failed: {e:#}");
                s.last_error = Some(format!("{e:#}"));
            }
        }
    }

    async fn tick_one(&self, s: &mut Session) -> Result<()> {
        let r = &mut s.record;
        if !r.desired_running || r.expired {
            return Ok(());
        }
        let driver = self.driver(&r.driver)?;
        let info = driver.inspect(&r.id).await?;
        let timeout = r.applied.runtime.resources.timeout_duration()?;
        match info {
            Some(SandboxInfo {
                state: SandboxState::Running,
                started_at: Some(t),
                ..
            }) if SystemTime::now().duration_since(t).unwrap_or_default() >= timeout => {
                tracing::info!(session = %r.id, "timeout reached ({}): stopping", r.applied.runtime.resources.timeout);
                driver.stop(&r.id).await?;
                r.expired = true;
                self.save(r)?;
                s.warnings.push(format!(
                    "stopped after runtime.resources.timeout ({}); run `agentd up` to start again",
                    r.applied.runtime.resources.timeout
                ));
            }
            Some(SandboxInfo {
                state: SandboxState::Running,
                ..
            }) => {
                s.last_error = None;
            }
            // Gone or stopped behind our back: bring it back to the applied spec.
            _ => {
                tracing::info!(session = %r.id, "sandbox missing or stopped: reconciling");
                let host = self.host_context(driver.as_ref()).await?;
                let desired = sandbox::build(&r.id, &r.spec_path, &r.applied, &host)?;
                apply(driver.as_ref(), &desired).await?;
                s.last_error = None;
            }
        }
        Ok(())
    }

    /// React to an edit of a watched agent.yaml.
    pub async fn on_file_changed(&self, path: &Path) {
        let mut sessions = self.sessions.lock().await;
        let ids: Vec<String> = sessions
            .values()
            .filter(|s| {
                s.record.spec_path == path
                    || path.canonicalize().ok().as_deref() == Some(&s.record.spec_path)
            })
            .map(|s| s.record.id.clone())
            .collect();
        for id in ids {
            let s = sessions.get_mut(&id).expect("listed above");
            if let Err(e) = self.reconcile_file(s).await {
                tracing::warn!(session = %id, "applying agent.yaml edit failed: {e:#}");
                s.last_error = Some(format!("{e:#}"));
            }
        }
    }

    async fn reconcile_file(&self, s: &mut Session) -> Result<()> {
        let r = &s.record;
        let text = match std::fs::read_to_string(&r.spec_path) {
            Ok(t) => t,
            Err(e) => {
                s.pending = Some(Pending {
                    reason: PendingReason::Invalid,
                    changes: vec![],
                });
                s.last_error = Some(format!("cannot read {}: {e}", r.spec_path.display()));
                return Ok(());
            }
        };
        let spec = match agentd_spec::resolve(&text, r.profile.as_deref()) {
            Ok((_, spec, _)) => spec,
            Err(e) => {
                s.pending = Some(Pending {
                    reason: PendingReason::Invalid,
                    changes: vec![],
                });
                s.last_error = Some(e.to_string());
                return Ok(());
            }
        };
        s.last_error = None;
        let changes = agentd_policy::diff(&r.applied, &spec);
        if changes.is_empty() {
            s.pending = None;
            return Ok(());
        }
        if agentd_policy::needs_approval(&changes) {
            tracing::info!(session = %r.id, "agent.yaml widens access: waiting for approval");
            s.pending = Some(Pending {
                reason: PendingReason::NeedsApproval,
                changes,
            });
            return Ok(());
        }
        if spec.runtime.driver != r.driver {
            s.pending = Some(Pending {
                reason: PendingReason::NeedsRestart,
                changes,
            });
            return Ok(());
        }
        let driver = self.driver(&r.driver)?;
        let host = self.host_context(driver.as_ref()).await?;
        let desired = sandbox::build(&r.id, &r.spec_path, &spec, &host)?;
        let tightens = changes.iter().any(|c| c.direction == Direction::Tighten);
        let in_place = match driver.inspect(&r.id).await? {
            Some(info) => {
                info.labels.get(LABEL_SPEC_DIGEST) == desired.sandbox.labels.get(LABEL_SPEC_DIGEST)
            }
            None => true,
        };
        // Tightening applies now even if it means recreating; neutral changes
        // that would restart the agent wait for `agentd up`.
        if !in_place && !tightens {
            s.pending = Some(Pending {
                reason: PendingReason::NeedsRestart,
                changes,
            });
            return Ok(());
        }
        let actions = apply(driver.as_ref(), &desired).await?;
        tracing::info!(session = %r.id, ?actions, "applied agent.yaml edit");
        s.record.applied = spec;
        s.record.expired = false;
        self.save(&s.record)?;
        s.pending = None;
        s.warnings = desired.warnings;
        Ok(())
    }
}

/// Move the sandbox to `desired`: create, update in place, or recreate.
pub async fn apply(driver: &dyn SandboxDriver, desired: &Desired) -> Result<Vec<String>> {
    let name = &desired.sandbox.name;
    let mut actions = vec![];
    let actual = driver.inspect(name).await?;
    let Some(actual) = actual else {
        driver.create(&desired.sandbox).await?;
        driver.start(name).await?;
        return Ok(vec!["created sandbox".into()]);
    };
    if actual.labels.get(LABEL_SPEC_DIGEST) != desired.sandbox.labels.get(LABEL_SPEC_DIGEST) {
        driver.destroy(name).await?;
        driver.create(&desired.sandbox).await?;
        driver.start(name).await?;
        return Ok(vec![
            "recreated sandbox (image, isolation, mounts or environment changed)".into(),
        ]);
    }
    let (a, d) = (actual.resources, desired.sandbox.resources);
    if (a.cpus - d.cpus).abs() > 1e-9 || a.memory_bytes != d.memory_bytes || a.pids != d.pids {
        driver.update_resources(name, &d).await?;
        let mut what = vec![];
        if (a.cpus - d.cpus).abs() > 1e-9 {
            what.push(format!("cpus {} → {}", a.cpus, d.cpus));
        }
        if a.memory_bytes != d.memory_bytes {
            what.push(format!(
                "memory {} → {}",
                human_bytes(a.memory_bytes),
                human_bytes(d.memory_bytes)
            ));
        }
        if a.pids != d.pids {
            what.push(format!("pids {} → {}", a.pids, d.pids));
        }
        actions.push(format!("updated resources in place: {}", what.join(", ")));
    }
    if actual.state != SandboxState::Running {
        driver.start(name).await?;
        actions.push("started sandbox".into());
    }
    if actions.is_empty() {
        actions.push("no changes".into());
    }
    Ok(actions)
}

pub fn human_bytes(b: u64) -> String {
    const UNITS: [(&str, u64); 4] = [
        ("Ti", 1 << 40),
        ("Gi", 1 << 30),
        ("Mi", 1 << 20),
        ("Ki", 1 << 10),
    ];
    for (u, n) in UNITS {
        if b >= n && b % n == 0 {
            return format!("{}{u}", b / n);
        }
    }
    format!("{b}")
}

/// Changes formatted for people, widening first.
pub fn describe_changes(changes: &[Change]) -> Vec<String> {
    let mut c: Vec<&Change> = changes.iter().collect();
    c.sort_by_key(|c| c.direction);
    c.iter()
        .map(|c| {
            let tag = match c.direction {
                Direction::Widen => "WIDENS ",
                Direction::Tighten => "tightens",
                Direction::Neutral => "        ",
            };
            format!("{tag}  {}: {}", c.field, c.summary)
        })
        .collect()
}
