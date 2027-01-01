//! The daemon core: sessions, reconcile, approval, timeouts, file watching.
//!
//! Transport-free so tests can drive it directly; `server.rs` puts it on the
//! Unix socket.
//!
//! **Desired state** is the resolved agent.yaml. **Applied** is the last spec the
//! daemon acted on, persisted per session (like Kubernetes' last-applied
//! configuration: status, not configuration). **Actual** is whatever the driver
//! reports. Reconcile moves actual toward applied. A new spec becomes applied
//! when `fortling up` (with approval, if it widens access) or the file watcher
//! accepts it.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use fortling_api::files::{FilesReport, FilesUpdate, SharedFile};
use fortling_api::{
    AgentCli, NeedsApproval, Pending, PendingReason, Phase, SessionStatus, UpRequest, UpResponse,
    exec,
};
use fortling_driver::{
    ExecRequest, ExecSession, LABEL_SPEC_DIGEST, ProxySpec, Registry, SandboxDriver, SandboxInfo,
    SandboxState,
};
use fortling_policy::{Change, Direction};
use fortling_secrets::{SecretRef, SecretStore, SecretValue};
use fortling_spec::ResolvedSpec;
use fortling_spec::auth::{self, User, UserSettings};
use fortling_spec::catalog;
use fortling_spec::model::valid_repository;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::activity;
use crate::agent_cli;
use crate::egress::{self, SessionFiles};
use crate::images;
use crate::preview;
use crate::sandbox::{self, Desired, HostContext, NetPlan};
use crate::terminal;
use crate::user_files::{self, Guard};

/// Why a sandbox that is not running cannot be used, and how to get it back.
/// `limit` is the timeout that stopped it, if one did.
fn not_running(limit: Option<&str>) -> String {
    let (why, button) = match limit {
        Some(t) => (
            format!("stopped after reaching its {t} time limit"),
            "Restart",
        ),
        None => ("is not running".to_string(), "Start"),
    };
    format!(
        "The sandbox {why}. Click {button} in the fortling app, or run `fortling up` in the project folder."
    )
}

pub struct Config {
    pub state_dir: PathBuf,
    /// How often to check timeouts and drift.
    pub tick: Duration,
    pub home: Option<PathBuf>,
    /// Image (or driver artefact) that runs `fortling-proxy`.
    pub proxy_image: String,
    /// How Start makes `proxy_image` when it is missing (D66). `None`: it
    /// must exist already (a custom `FORTLING_PROXY_IMAGE`, tests).
    pub helper: Option<crate::helpers::HelperImage>,
    /// Where real secret values come from.
    pub secrets: Arc<dyn SecretStore>,
    /// Tests only: extra roots the proxies trust for upstream TLS.
    pub test_upstream_roots_pem: Option<String>,
    /// Tests only: extra keys trusted to sign agent catalog updates.
    pub catalog_keys: Vec<[u8; 32]>,
    /// How often commands noted inside running sandboxes are collected into
    /// the session log (M6).
    pub activity_poll: Duration,
}

/// The proxy image when this build cannot make one: the tag
/// scripts/build-images.sh builds. Never pulled.
pub fn default_proxy_image() -> String {
    format!("fortling-proxy:{}", env!("CARGO_PKG_VERSION"))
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
    /// Secret name → placeholder the sandbox sees. Not secret; stable for the
    /// life of the session so the sandbox's environment does not change.
    #[serde(default)]
    placeholders: BTreeMap<String, String>,
    /// The image resolved at `fortling up` (catalog + agent layer). Absent in
    /// records written before M5.
    #[serde(default)]
    image: Option<images::Resolved>,
    /// The agent CLI found in an image fortling did not build. Absent for other
    /// images, and when it could not be checked.
    #[serde(default)]
    found_cli: Option<agent_cli::Found>,
    /// What the repo alone granted when last approved or applied (without the
    /// user's sign-in layer); approval compares against this. Absent in records
    /// written before M5.5, where `applied` is the same thing.
    #[serde(default)]
    approved: Option<ResolvedSpec>,
}

impl Record {
    fn approved(&self) -> &ResolvedSpec {
        self.approved.as_ref().unwrap_or(&self.applied)
    }
}

/// What a proxied sandbox needs: how to build it, and what to tell its proxy.
struct Prepared {
    plan: NetPlan,
    values: std::collections::HashMap<String, String>,
    ca: Option<fortling_proxy::protocol::Ca>,
}

/// Where `prepare` gets secret values.
#[derive(Clone, Copy)]
enum Read {
    /// From the keychain (or environment): `up` only, i.e. the person asked.
    Store,
    /// Background work: values from the last `up` in this daemon run.
    Background,
}

/// Background work needs a secret that only `up` may read (D60).
#[derive(Debug)]
struct NeedsStart;

impl std::fmt::Display for NeedsStart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "fortling restarted: click Start (or run `fortling up`) to reconnect this session's \
             network; until then it has none. fortling does not read the keychain on its own.",
        )
    }
}

impl std::error::Error for NeedsStart {}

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
    egress: egress::Controller,
    terminals: terminal::Terminals,
    previews: preview::Previews,
    versions: images::Versions,
    log: Arc<activity::Log>,
    workspaces: activity::Workspaces,
    /// Secret values read at each session's last `up` in this daemon run,
    /// reused by background work so only `up` (Start) reads the keychain
    /// (D60). Memory only; lost when the daemon restarts.
    secret_values: StdMutex<HashMap<String, HashMap<String, String>>>,
    /// One helper image build at a time (two Starts at once build it once).
    helper_build: Mutex<()>,
    shutdown: tokio::sync::Notify,
}

/// What the agent terminal runs, from the applied spec.
fn launch_of(r: &Record) -> terminal::Launch {
    let agent = &r.applied.agent;
    terminal::Launch {
        command: agent.command.clone(),
        env: agent
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        workdir: sandbox::WORKSPACE.into(),
    }
}

/// Digest of a resolved spec, used to bind an approval to exactly what was shown.
pub fn spec_digest(spec: &ResolvedSpec, profile: Option<&str>) -> String {
    approval_digest(spec, profile, None)
}

/// As [`spec_digest`], also covering credential hosts from the catalog that
/// the approval would accept.
fn approval_digest(
    spec: &ResolvedSpec,
    profile: Option<&str>,
    catalog: Option<&auth::Unapproved>,
) -> String {
    let json = match catalog {
        None => serde_json::to_vec(&(spec, profile)),
        Some(u) => serde_json::to_vec(&(spec, profile, u)),
    }
    .expect("spec serializes");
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
        let log = Arc::new(activity::Log::new(&cfg.state_dir));
        let egress = egress::Controller::new(log.clone());
        Ok(Arc::new(Self {
            versions: images::Versions::new(&cfg.state_dir),
            cfg,
            registry,
            sessions: Mutex::new(sessions),
            watcher: StdMutex::new(None),
            egress,
            terminals: terminal::Terminals::with_log(log.clone()),
            log,
            workspaces: activity::Workspaces::default(),
            secret_values: StdMutex::default(),
            previews: preview::Previews::default(),
            helper_build: Mutex::new(()),
            shutdown: tokio::sync::Notify::new(),
        }))
    }

    /// Ask the process running this daemon to exit (`POST /v1/shutdown`).
    /// Sandboxes keep running; agent terminals end (D36).
    pub fn request_shutdown(&self) {
        self.shutdown.notify_one();
    }

    pub async fn shutdown_requested(&self) {
        self.shutdown.notified().await;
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
        {
            let s = self.sessions.try_lock().expect("no contention at startup");
            for sess in s.values() {
                self.watch_workspace(&sess.record);
            }
        }

        let me = self.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(me.cfg.activity_poll);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                iv.tick().await;
                me.collect_activity().await;
            }
        });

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
        self.registry
            .connect(name)
            .ok_or_else(|| {
                anyhow!(
                    "unknown runtime.driver '{name}' (available: {})",
                    self.registry.names().join(", ")
                )
            })?
            .map_err(Into::into)
    }

    /// Make fortling's helper image (egress proxy, preview relay) if `spec`
    /// needs it and the runtime does not have it (D66). Only Start does this:
    /// from source it takes minutes, too long for background work.
    async fn ensure_helper(
        &self,
        driver: &dyn SandboxDriver,
        spec: &ResolvedSpec,
        actions: &mut Vec<String>,
    ) -> Result<()> {
        let Some(h) = &self.cfg.helper else {
            return Ok(());
        };
        if !egress::needs_proxy(spec) && !sandbox::wants_previews(spec) {
            return Ok(());
        }
        let _one = self.helper_build.lock().await;
        if driver.has_image(&h.tag).await? {
            return Ok(());
        }
        let arch = driver
            .capabilities()
            .await
            .context("querying driver capabilities")?
            .arch;
        let req = h.request(arch.as_deref())?;
        if h.compiles() {
            tracing::info!(image = %h.tag, "building fortling's helper image from source: first Start only, a few minutes");
        }
        driver
            .build_image(&req)
            .await
            .with_context(|| format!("making fortling's helper image {}", h.tag))?;
        tracing::info!(image = %h.tag, "helper image ready");
        actions.push(format!("built helper image {}", h.tag));
        Ok(())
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
            helper_image: self.cfg.proxy_image.clone(),
            user_files: None,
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

    /// Prepare the network plan (placeholders, CA, trust files) and read the
    /// secret values. `None` when the spec allows no egress and has no secrets.
    async fn prepare(
        &self,
        id: &str,
        spec: &ResolvedSpec,
        old: &BTreeMap<String, String>,
        read: Read,
    ) -> Result<Option<Prepared>> {
        if !egress::needs_proxy(spec) {
            return Ok(None);
        }
        let files = SessionFiles::new(&self.cfg.state_dir, id);
        let values = match read {
            Read::Store => {
                let v = egress::read_secrets(self.cfg.secrets.clone(), spec).await?;
                self.secret_values
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), v.clone());
                v
            }
            Read::Background => self.background_values(id, spec).await?,
        };
        let ca = if spec.secrets.is_empty() {
            None
        } else {
            Some(files.ensure_ca(id)?)
        };
        std::fs::create_dir_all(files.net_dir())?;
        let plan = NetPlan {
            proxy: ProxySpec {
                image: self.cfg.proxy_image.clone(),
                scratch_dir: files.net_dir(),
            },
            placeholders: egress::placeholders(spec, old),
            trust: ca.as_ref().map(|_| (files.bundle(), files.ca_cert())),
        };
        Ok(Some(Prepared { plan, values, ca }))
    }

    /// Secret values for background work: those read at this session's last
    /// `up`, plus `env://` ones (no prompt). A keychain secret not read since
    /// the daemon started fails with [`NeedsStart`]: reading it could show a
    /// keychain prompt the person did not ask for.
    async fn background_values(
        &self,
        id: &str,
        spec: &ResolvedSpec,
    ) -> Result<HashMap<String, String>> {
        let cached = self
            .secret_values
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
        let mut out = HashMap::new();
        let mut from_env = spec.clone();
        from_env.secrets.clear();
        for (name, s) in &spec.secrets {
            if let Some(v) = cached.get(name) {
                out.insert(name.clone(), v.clone());
            } else if s.from.starts_with("env://") {
                from_env.secrets.insert(name.clone(), s.clone());
            } else {
                return Err(NeedsStart.into());
            }
        }
        out.extend(egress::read_secrets(self.cfg.secrets.clone(), &from_env).await?);
        Ok(out)
    }

    /// Tell the sandbox's proxy what to enforce, and wait until it does.
    async fn push_egress(
        &self,
        driver: &dyn SandboxDriver,
        id: &str,
        spec: &ResolvedSpec,
        p: &Prepared,
    ) -> Result<()> {
        let info = driver
            .inspect(id)
            .await?
            .ok_or_else(|| anyhow!("sandbox '{id}' is gone"))?;
        let proxy = info
            .proxy
            .ok_or_else(|| anyhow!("sandbox '{id}' has no egress proxy"))?;
        let listen = proxy
            .address
            .ok_or_else(|| anyhow!("the egress proxy of '{id}' is not running"))?;
        self.log.set_secrets(id, &p.values);
        let cfg = egress::proxy_config(
            egress::ConfigInputs {
                spec,
                placeholders: &p.plan.placeholders,
                values: &p.values,
                ca: p.ca.as_ref(),
                listen,
                extra_upstream_roots_pem: self.cfg.test_upstream_roots_pem.as_deref(),
            },
            self.egress.next_generation(),
        )?;
        self.egress
            .push(driver, id, cfg)
            .await
            .context("configuring the egress proxy")
    }

    /// The last `n` entries of a session's log, optionally of one category
    /// (`activity::categories`).
    pub fn log(
        &self,
        id: &str,
        n: usize,
        category: Option<&str>,
    ) -> Result<Vec<serde_json::Value>> {
        self.log.tail(id, n, category)
    }

    /// Watch the session's workspace on the host for the log.
    fn watch_workspace(&self, r: &Record) {
        if let Some(root) = workspace_root(r) {
            self.workspaces.watch(self.log.clone(), &r.id, &root);
        }
    }

    /// Move commands noted inside running sandboxes into their logs. Only
    /// sandboxes on a fortling agent layer have the hook (`activity::BASH_HOOK`).
    pub async fn collect_activity(&self) {
        let targets: Vec<(String, String)> = {
            let sessions = self.sessions.lock().await;
            sessions
                .values()
                .filter(|s| s.record.desired_running && !s.record.expired)
                .filter(|s| {
                    s.record
                        .image
                        .as_ref()
                        .is_some_and(|i| i.agent_version.is_some())
                })
                .map(|s| (s.record.id.clone(), s.record.driver.clone()))
                .collect()
        };
        for (id, driver) in targets {
            let Ok(driver) = self.driver(&driver) else {
                continue;
            };
            match activity::collect_commands(driver.as_ref(), &id).await {
                Ok(entries) => {
                    for e in entries {
                        self.log.append(&id, "sandbox", e);
                    }
                }
                Err(e) => tracing::debug!(session = %id, "collecting commands: {e:#}"),
            }
        }
    }

    fn forget(&self, id: &str) {
        self.terminals.forget(id);
        self.workspaces.forget(id);
        self.log.forget_secrets(id);
        self.secret_values.lock().unwrap().remove(id);
        self.previews.forget(id);
        let _ = std::fs::remove_dir_all(SessionFiles::new(&self.cfg.state_dir, id).dir);
        let _ = std::fs::remove_file(
            self.cfg
                .state_dir
                .join("sessions")
                .join(format!("{id}.json")),
        );
    }

    /// `fortling up`.
    pub async fn up(&self, req: UpRequest) -> Result<UpResponse, UpError> {
        let spec_path = req
            .spec_path
            .canonicalize()
            .with_context(|| format!("{}", req.spec_path.display()))
            .map_err(UpError::Invalid)?;
        let text = std::fs::read_to_string(&spec_path)
            .with_context(|| format!("reading {}", spec_path.display()))
            .map_err(UpError::Invalid)?;
        // Approval is about what the repo grants; the user's own sign-in is
        // layered on afterwards and needs no approval (M5.5).
        let (_, repo_spec, _) = fortling_spec::resolve(&text, req.profile.as_deref())
            .map_err(|e| UpError::Invalid(anyhow!(e)))?;
        let mut settings = self.user_settings().map_err(UpError::Invalid)?;
        let loaded = self.catalog();
        // Hosts a catalog update adds to where the user's credential goes are
        // approved here too, with the repo's changes (M5.6). Not asked when
        // the repo defines that secret itself (the user layer then adds none).
        let unapproved = auth::unapproved(
            &repo_spec.agent.name,
            User {
                settings: &settings,
                catalog: &loaded.catalog,
            },
        )
        .filter(|u| !repo_spec.secrets.contains_key(&u.env));
        let id = fortling_api::session_id(&spec_path);

        let existing = self
            .sessions
            .lock()
            .await
            .get(&id)
            .map(|s| s.record.clone());
        let approved = existing
            .as_ref()
            .map(|r| r.approved().clone())
            .unwrap_or_else(fortling_policy::baseline);
        let mut changes = fortling_policy::diff(&approved, &repo_spec);
        if let Some(u) = &unapproved {
            changes.extend(catalog_changes(u));
        }
        let digest = approval_digest(&repo_spec, req.profile.as_deref(), unapproved.as_ref());
        if fortling_policy::needs_approval(&changes)
            && req.approve.as_deref() != Some(digest.as_str())
        {
            return Err(UpError::NeedsApproval(NeedsApproval {
                session: id,
                changes,
                digest,
            }));
        }
        if let Some(u) = &unapproved {
            settings.approve(&u.keychain, &u.hosts);
            self.save_settings(&settings).map_err(UpError::Failed)?;
            tracing::info!(agent = %u.agent, hosts = ?u.hosts, "approved catalog hosts for {}", u.keychain);
        }
        let (_, spec, mut spec_warnings) = fortling_spec::resolve_for(
            &text,
            req.profile.as_deref(),
            Some(User {
                settings: &settings,
                catalog: &loaded.catalog,
            }),
        )
        .map_err(|e| UpError::Invalid(anyhow!(e)))?;
        spec_warnings.extend(loaded.warnings.iter().cloned());

        let driver = self
            .driver(&spec.runtime.driver)
            .map_err(UpError::Invalid)?;
        // Build or find the image first, without holding the sessions lock: a
        // first build takes minutes.
        let mut build_actions = vec![];
        let mut image_warnings = vec![];
        let image = images::resolve(
            driver.as_ref(),
            &spec,
            &loaded.catalog,
            &self.versions,
            &mut build_actions,
            &mut image_warnings,
        )
        .await
        .map_err(UpError::Invalid)?;
        self.ensure_helper(driver.as_ref(), &spec, &mut build_actions)
            .await?;
        let mut sessions = self.sessions.lock().await;
        // Switching drivers: remove the sandbox from the old one first.
        if let Some(old) = &existing
            && old.driver != spec.runtime.driver
            && let Ok(old_driver) = self.driver(&old.driver)
        {
            old_driver.destroy(&id).await.map_err(anyhow::Error::from)?;
        }
        let mut host = self.host_context(driver.as_ref()).await?;
        let shared_dir = user_files::dir(&self.cfg.state_dir, &id);
        host.user_files = Some(shared_dir.clone());
        let old_placeholders = existing
            .as_ref()
            .map(|r| r.placeholders.clone())
            .unwrap_or_default();
        let prepared = self
            .prepare(&id, &spec, &old_placeholders, Read::Store)
            .await
            .map_err(UpError::Invalid)?;
        let desired = sandbox::build(
            &id,
            &spec_path,
            &spec,
            &host,
            prepared.as_ref().map(|p| &p.plan),
            &image,
        )
        .map_err(UpError::Invalid)?;
        // Only `up` copies the user's files (D80).
        let mut shared_warnings = {
            let (dir, guard, files) = (shared_dir.clone(), self.guard(), settings.files.clone());
            tokio::task::spawn_blocking(move || user_files::write(&dir, &guard, &files))
                .await
                .map_err(anyhow::Error::from)??
        };
        user_files::write_note(&shared_dir, &spec, &desired.sandbox)?;
        let mut actions = build_actions;
        actions.extend(self.apply_to_session(driver.as_ref(), &desired).await?);
        shared_warnings
            .extend(user_files::import_note(driver.as_ref(), &id, &spec.agent.name).await);
        if let Some(p) = &prepared {
            self.push_egress(driver.as_ref(), &id, &spec, p).await?;
            actions.push(egress_summary(&spec));
        } else {
            self.egress.forget(&id).await;
        }

        let mut record = Record {
            id: id.clone(),
            spec_path: spec_path.clone(),
            profile: req.profile.clone(),
            driver: spec.runtime.driver.clone(),
            applied: spec,
            desired_running: true,
            expired: false,
            placeholders: prepared.map(|p| p.plan.placeholders).unwrap_or_default(),
            image: Some(image),
            found_cli: None,
            approved: Some(repo_spec),
        };
        let agent = &record.applied.agent;
        // Catalog images are known to have it.
        if !record.applied.runtime.image.starts_with("base/")
            && let Some(a) = loaded.catalog.agent(&agent.name)
        {
            let launch = launch_of(&record);
            record.found_cli = agent_cli::check(driver.as_ref(), &id, &launch, &a.bin).await;
            if let Some(f) = &record.found_cli
                && f.cli == AgentCli::Missing
            {
                image_warnings.push(agent_cli::missing_warning(
                    &launch.command[0],
                    &record.applied.runtime.image,
                ));
            }
        }
        self.save(&record)?;
        self.watch_workspace(&record);
        let mut warnings = spec_warnings;
        warnings.extend(image_warnings);
        warnings.extend(desired.warnings);
        warnings.extend(shared_warnings);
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
        self.resume_agent(&sessions[&id].record).await;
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
        self.previews.stopped(id);
        self.terminals.interrupted(id).await;
        self.egress.forget(id).await;
        s.record.desired_running = false;
        self.save(&s.record)?;
        Ok(Some(self.status_of(s).await))
    }

    /// Destroy the sandbox and forget the session. Returns false if unknown.
    pub async fn down(&self, id: &str) -> Result<bool> {
        self.down_with(id, false).await.map(|r| r.is_some())
    }

    /// Remove the sandbox; with `purge`, also its home and cache volumes.
    /// Returns the volumes removed, or `None` if there was no such session.
    pub async fn down_with(&self, id: &str, purge: bool) -> Result<Option<Vec<String>>> {
        let mut sessions = self.sessions.lock().await;
        let Some(s) = sessions.get(id) else {
            return Ok(None);
        };
        let driver = self.driver(&s.record.driver)?;
        driver.destroy(id).await?;
        let removed = if purge {
            driver.remove_volumes(id).await?
        } else {
            vec![]
        };
        self.egress.forget(id).await;
        sessions.remove(id);
        self.forget(id);
        Ok(Some(removed))
    }

    fn settings_path(&self) -> PathBuf {
        self.cfg.state_dir.join("settings.json")
    }

    /// The user's settings (`<state>/settings.json`); defaults if absent.
    pub fn user_settings(&self) -> Result<UserSettings> {
        match std::fs::read(self.settings_path()) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("{}", self.settings_path().display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UserSettings::default()),
            Err(e) => Err(e).with_context(|| format!("{}", self.settings_path().display())),
        }
    }

    fn save_settings(&self, s: &UserSettings) -> Result<()> {
        let path = self.settings_path();
        let tmp = path.with_extension("json.tmp");
        std::fs::create_dir_all(&self.cfg.state_dir)?;
        std::fs::write(&tmp, serde_json::to_vec_pretty(s)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// The shared-files folder a session's last `up` wrote. Sessions without
    /// one are left as they are until the next `up`.
    fn shared_dir(&self, id: &str) -> Option<PathBuf> {
        Some(user_files::dir(&self.cfg.state_dir, id)).filter(|d| user_files::ready(d))
    }

    fn guard(&self) -> Guard {
        Guard::new(self.cfg.home.as_deref(), &self.cfg.state_dir)
    }

    async fn scan(&self, files: Vec<SharedFile>) -> Result<FilesReport> {
        let guard = self.guard();
        Ok(tokio::task::spawn_blocking(move || user_files::report(&guard, &files)).await?)
    }

    /// The user's shared files, and what each would share now.
    pub async fn files(&self) -> Result<FilesReport> {
        self.scan(self.user_settings()?.files).await
    }

    /// What a changed list would share. Saves nothing.
    pub async fn check_files(&self, update: FilesUpdate) -> Result<FilesReport> {
        let files = user_files::normalize(update.files, self.cfg.home.as_deref())?;
        self.scan(files).await
    }

    /// Save the list. A new entry that cannot be shared is refused; a saved one
    /// that has since broken does not stop other changes. Sessions pick the
    /// list up at their next `up`.
    pub async fn set_files(&self, update: FilesUpdate) -> Result<FilesReport> {
        let files = user_files::normalize(update.files, self.cfg.home.as_deref())?;
        let report = self.scan(files.clone()).await?;
        let mut settings = self.user_settings()?;
        for e in &report.entries {
            let saved = settings
                .files
                .iter()
                .any(|f| f.path == e.entry.path && f.kind == e.entry.kind);
            if let Some(error) = &e.error
                && !saved
            {
                bail!("{}: {error}", e.entry.path.display());
            }
        }
        settings.files = files;
        self.save_settings(&settings)?;
        Ok(report)
    }

    /// The effective agent catalog (built-in, signed update, local file).
    pub fn catalog(&self) -> catalog::Loaded {
        let l =
            catalog::Store::with_keys(&self.cfg.state_dir, self.cfg.catalog_keys.clone()).load();
        for w in &l.warnings {
            tracing::warn!("{w}");
        }
        l
    }

    /// Every catalog agent's sign-in: the choice, and which values are stored.
    pub async fn auth(&self) -> Result<Vec<fortling_api::AgentAuthStatus>> {
        let settings = self.user_settings()?;
        let catalog = self.catalog().catalog;
        let store = self.cfg.secrets.clone();
        tokio::task::spawn_blocking(move || {
            catalog
                .agents
                .iter()
                .filter(|(_, a)| !a.credentials.is_empty())
                .map(|(name, a)| auth_status(store.as_ref(), &settings, &catalog, name, a))
                .collect()
        })
        .await
        .map_err(Into::into)
    }

    /// Choose (or clear) an agent's credential, storing a new value first if
    /// given. Sessions pick it up at their next `up`.
    pub async fn set_auth(
        &self,
        agent: &str,
        update: fortling_api::AuthUpdate,
    ) -> Result<fortling_api::AgentAuthStatus> {
        let catalog = self.catalog().catalog;
        let a = catalog
            .agent(agent)
            .filter(|a| !a.credentials.is_empty())
            .ok_or_else(|| {
                anyhow!(
                    "'{agent}' has no sign-in in the agent catalog (known: {})",
                    catalog
                        .agents
                        .iter()
                        .filter(|(_, a)| !a.credentials.is_empty())
                        .map(|(n, _)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?
            .clone();
        let cred = match &update.credential {
            Some(id) => Some(a.credential(id).ok_or_else(|| {
                anyhow!(
                    "{agent} has no credential '{id}' (known: {})",
                    a.credentials
                        .iter()
                        .map(|c| c.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?),
            None => None,
        };
        if let Some(value) = update.value {
            let cred = cred.ok_or_else(|| anyhow!("a value needs a credential"))?;
            self.store_value(&cred.keychain, &value).await?;
        }
        let mut settings = self.user_settings()?;
        match cred {
            // Choosing a credential approves the hosts shown for it.
            Some(c) => {
                settings.auth.insert(agent.into(), c.id.clone());
                settings.approve(&c.keychain, &c.hosts);
            }
            None => {
                settings.auth.remove(agent);
            }
        };
        self.save_settings(&settings)?;
        let store = self.cfg.secrets.clone();
        let name = agent.to_string();
        tokio::task::spawn_blocking(move || {
            auth_status(store.as_ref(), &settings, &catalog, &name, &a)
        })
        .await
        .map_err(Into::into)
    }

    /// Store a token or key a person pasted at `keychain`.
    async fn store_value(&self, keychain: &str, value: &str) -> Result<()> {
        let value = value.trim().to_string();
        if value.is_empty() || value.len() > 8192 || value.chars().any(char::is_whitespace) {
            bail!("that does not look like a token or key (empty, too long, or contains spaces)");
        }
        let r: SecretRef = keychain.parse()?;
        if !matches!(r, SecretRef::Keychain { .. }) {
            bail!("{keychain} is not a keychain item");
        }
        let store = self.cfg.secrets.clone();
        tokio::task::spawn_blocking(move || store.set(&r, &SecretValue::new(value))).await??;
        Ok(())
    }

    /// Whether `repository` is connected, and whether its token is stored.
    pub async fn github(&self, repository: &str) -> Result<fortling_api::GithubStatus> {
        if !valid_repository(repository) {
            bail!("'{repository}' is not an owner/name repository");
        }
        let connected = self
            .user_settings()?
            .github
            .contains(&repository.to_ascii_lowercase());
        let r: SecretRef = auth::github_keychain(repository).parse()?;
        let store = self.cfg.secrets.clone();
        // Existence only: status must not read the token.
        let stored = tokio::task::spawn_blocking(move || store.exists(&r).unwrap_or(false)).await?;
        Ok(fortling_api::GithubStatus {
            repository: repository.into(),
            connected,
            stored,
        })
    }

    /// Connect or disconnect `repository`, storing a new token first if given.
    /// Sessions pick it up at their next `up`.
    pub async fn set_github(
        &self,
        repository: &str,
        update: fortling_api::GithubUpdate,
    ) -> Result<fortling_api::GithubStatus> {
        let current = self.github(repository).await?;
        let key = repository.to_ascii_lowercase();
        if update.connected {
            match &update.value {
                Some(value) => {
                    self.store_value(&auth::github_keychain(repository), value)
                        .await?
                }
                None if !current.stored => bail!("no token is stored for {repository}"),
                None => {}
            }
        }
        let mut settings = self.user_settings()?;
        if update.connected {
            settings.github.insert(key);
        } else {
            settings.github.remove(&key);
        }
        self.save_settings(&settings)?;
        self.github(repository).await
    }

    /// The driver for fortling's own tool runs and builds outside a session.
    fn tool_driver(&self) -> Result<Arc<dyn SandboxDriver>> {
        let docker = match self.registry.connect("docker") {
            Some(Ok(d)) => return Ok(d),
            other => other,
        };
        self.registry
            .names()
            .iter()
            .find_map(|n| self.registry.get(n))
            .ok_or_else(|| match docker {
                Some(Err(e)) => e.into(),
                _ => anyhow!("no sandbox driver available"),
            })
    }

    /// Known agent CLIs, their installed versions and (optionally) the latest.
    pub async fn agents(&self, check_latest: bool) -> Result<Vec<fortling_api::AgentInfo>> {
        let driver = if check_latest {
            Some(self.tool_driver()?)
        } else {
            None
        };
        let mut out = vec![];
        for (name, a) in &self.catalog().catalog.agents {
            let latest = match &driver {
                Some(d) => Some(images::latest(d.as_ref(), "node-24", a).await?),
                None => None,
            };
            out.push(fortling_api::AgentInfo {
                name: name.clone(),
                package: a.npm.clone(),
                current: self.versions.current(name),
                latest,
            });
        }
        Ok(out)
    }

    /// Install `version` (default: the latest) of agent `name` for every
    /// catalog image a session uses it with (or base/node-24), and make it the
    /// version unpinned repos get. Running sessions switch at their next `up`.
    pub async fn update_agent(
        &self,
        name: &str,
        version: Option<String>,
    ) -> Result<fortling_api::AgentUpdated> {
        let catalog = self.catalog().catalog;
        let agent = catalog.agent(name).ok_or_else(|| {
            anyhow!(
                "unknown agent '{name}' (known: {})",
                catalog
                    .agents
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
        let driver = self.tool_driver()?;
        let version = match version {
            Some(v) if images::valid_version(&v) => v,
            Some(v) => bail!("'{v}' is not an exact version (e.g. 2.1.4)"),
            None => images::latest(driver.as_ref(), "node-24", agent).await?,
        };
        let mut bases: Vec<String> = {
            let sessions = self.sessions.lock().await;
            sessions
                .values()
                .filter(|s| s.record.applied.agent.name == name)
                .filter_map(|s| s.record.applied.runtime.image.strip_prefix("base/"))
                .filter(|b| images::base_tag(b).is_some())
                .map(str::to_string)
                .collect()
        };
        if bases.is_empty() {
            bases.push("node-24".into());
        }
        bases.sort();
        bases.dedup();
        let mut actions = vec![];
        for base in &bases {
            if let Some(req) = images::base_build(base)
                && driver.build_image(&req).await?
            {
                actions.push(format!("built image base/{base}"));
            }
            let req = images::agent_build(base, name, agent, &version)?;
            if driver
                .build_image(&req)
                .await
                .with_context(|| format!("installing {} {version}", agent.npm))?
            {
                actions.push(format!("installed {name} {version} on base/{base}"));
            }
        }
        self.versions.set(name, &version)?;
        Ok(fortling_api::AgentUpdated {
            agent: fortling_api::AgentInfo {
                name: name.into(),
                package: agent.npm.clone(),
                current: Some(version),
                latest: None,
            },
            actions,
        })
    }

    pub fn previews(&self) -> &preview::Previews {
        &self.previews
    }

    /// The session's previews: listening ports selected by `preview.ports`.
    pub async fn list_previews(&self, id: &str) -> Result<Vec<fortling_api::Preview>> {
        let preview_port = self
            .previews
            .port()
            .ok_or_else(|| anyhow!("the preview server is not running (see the daemon's log)"))?;
        let (driver, selected) = self.selected_previews(id).await?;
        drop(driver);
        let ports: Vec<u16> = selected.iter().map(|(l, _)| l.port).collect();
        self.previews.observe(id, &ports);
        let changes = self.workspaces.page_changes(id);
        Ok(preview::views(
            id,
            preview_port,
            &selected,
            |p| self.previews.rewrite_override(id, p),
            |p| {
                let (returns, live_reload) = self.previews.server_state(id, p);
                (changes + returns, live_reload)
            },
        ))
    }

    /// Toggle host rewrite for one preview (until the session goes away).
    pub async fn set_preview(
        &self,
        id: &str,
        port: u16,
        rewrite_host: bool,
    ) -> Result<Option<fortling_api::Preview>> {
        self.previews.set_rewrite(id, port, rewrite_host);
        Ok(self
            .list_previews(id)
            .await?
            .into_iter()
            .find(|p| p.port == port))
    }

    /// Where a preview request goes: the driver, and whether to rewrite Host.
    /// Fails unless `port` is currently one of the session's previews.
    pub async fn preview_target(
        &self,
        id: &str,
        port: u16,
    ) -> Result<(Arc<dyn SandboxDriver>, bool)> {
        let (driver, selected) = self.selected_previews(id).await?;
        let (_, rewrite) = selected
            .iter()
            .find(|(l, _)| l.port == port)
            .ok_or_else(|| anyhow!("port {port} is not a preview of {id} (nothing listening, or not in preview.ports)"))?;
        let rewrite = self.previews.rewrite_override(id, port).unwrap_or(*rewrite);
        Ok((driver, rewrite))
    }

    async fn selected_previews(
        &self,
        id: &str,
    ) -> Result<(
        Arc<dyn SandboxDriver>,
        Vec<(fortling_driver::ListeningPort, bool)>,
    )> {
        let (driver, spec) = {
            let sessions = self.sessions.lock().await;
            let s = sessions
                .get(id)
                .ok_or_else(|| anyhow!("no session '{id}'"))?;
            (
                self.driver(&s.record.driver)?,
                s.record.applied.preview.clone(),
            )
        };
        if !sandbox::wants_previews_of(&spec) {
            return Ok((driver, vec![]));
        }
        let listening = match self.previews.listening(id, &driver).await {
            Ok(l) => l,
            Err(e) => {
                let e = e.context(format!("checking {id} for dev servers"));
                return Err(self.explain(id, e).await);
            }
        };
        let selected = preview::select_ports(&spec.ports, spec.rewrite_host, &listening);
        Ok((driver, selected))
    }

    /// Attach to the session's agent terminal, starting the agent on first use.
    pub async fn attach_agent(
        &self,
        id: &str,
        size: Option<fortling_api::TermSize>,
    ) -> Result<terminal::Attachment> {
        let (driver, launch) = {
            let sessions = self.sessions.lock().await;
            let s = sessions
                .get(id)
                .ok_or_else(|| anyhow!("no session '{id}'"))?;
            (self.driver(&s.record.driver)?, launch_of(&s.record))
        };
        match self.terminals.attach(id, driver, launch, size).await {
            Ok(a) => Ok(a),
            Err(e) => Err(self.explain(id, e).await),
        }
    }

    /// `e`, unless the sandbox is not running: then why, and what to do.
    pub(crate) async fn explain(&self, id: &str, e: anyhow::Error) -> anyhow::Error {
        let found = {
            let sessions = self.sessions.lock().await;
            sessions.get(id).map(|s| {
                let r = &s.record;
                let limit = r
                    .expired
                    .then(|| r.applied.runtime.resources.timeout.clone());
                (r.driver.clone(), limit)
            })
        };
        let Some((driver, limit)) = found else {
            return e;
        };
        let Ok(driver) = self.driver(&driver) else {
            return e;
        };
        match driver.inspect(id).await {
            Ok(Some(i)) if i.state == SandboxState::Running => e,
            Ok(_) => anyhow!(not_running(limit.as_deref())),
            Err(_) => e,
        }
    }

    /// [`apply`], noting when it restarted the sandbox under the agent.
    async fn apply_to_session(
        &self,
        driver: &dyn SandboxDriver,
        desired: &Desired,
    ) -> Result<Vec<String>> {
        let id = &desired.sandbox.name;
        let instance = |i: Option<SandboxInfo>| i.map(|i| (i.id, i.started_at));
        let before = instance(driver.inspect(id).await?);
        let actions = apply(driver, desired).await?;
        if before != instance(driver.inspect(id).await?) {
            self.terminals.interrupted(id).await;
        }
        Ok(actions)
    }

    /// Call once the sandbox and its network are ready.
    async fn resume_agent(&self, r: &Record) {
        let resumed = match self.driver(&r.driver) {
            Ok(d) => self.terminals.resume(&r.id, d, launch_of(r)).await,
            Err(e) => Err(e),
        };
        if let Err(e) = resumed {
            tracing::warn!(session = %r.id, "restarting the agent failed: {e:#}");
        }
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
        self.log.append(
            id,
            "fortling",
            serde_json::json!({
                "kind": "command",
                "via": "exec",
                "cmd": activity::shell_join(&start.cmd),
            }),
        );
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

    /// Copy files a person picked into the running sandbox (D74).
    pub async fn attach_files(
        &self,
        id: &str,
        files: crate::attach::Checked,
    ) -> Result<Vec<fortling_api::attach::Attachment>> {
        let s = self
            .status(id)
            .await
            .ok_or_else(|| anyhow!("no session '{id}'"))?;
        if s.phase != Phase::Running {
            let limit = self.sessions.lock().await.get(id).and_then(|s| {
                let r = &s.record;
                r.expired
                    .then(|| r.applied.runtime.resources.timeout.clone())
            });
            bail!(not_running(limit.as_deref()));
        }
        let driver = self.driver(&s.driver)?;
        let done = crate::attach::copy(driver.as_ref(), id, files).await?;
        for a in &done {
            self.log.append(
                id,
                "fortling",
                serde_json::json!({
                    "kind": "attach",
                    "name": a.name,
                    "path": a.path,
                    "bytes": a.bytes,
                }),
            );
        }
        Ok(done)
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
        let installed = r.image.as_ref().and_then(|i| i.agent_version.clone());
        let (agent_cli, agent_version) = match (installed, &r.found_cli) {
            (Some(v), _) => (Some(AgentCli::Installed), Some(v)),
            (None, Some(f)) => (Some(f.cli), f.version.clone()),
            (None, None) => (None, None),
        };
        SessionStatus {
            id: r.id.clone(),
            spec_path: r.spec_path.clone(),
            workspace: workspace_root(r),
            profile: r.profile.clone(),
            driver: r.driver.clone(),
            phase,
            sandbox_id: info.as_ref().map(|i| i.id.clone()),
            image: info
                .as_ref()
                .map(|i| i.image.clone())
                .unwrap_or_else(|| r.applied.runtime.image.clone()),
            agent: r.applied.agent.name.clone(),
            agent_version,
            agent_cli,
            agent_pinned: r.applied.agent.version.is_some(),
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
            match self.tick_one(s).await {
                Err(e) if e.is::<NeedsStart>() => {
                    let msg = e.to_string();
                    if s.last_error.as_deref() != Some(msg.as_str()) {
                        tracing::info!(session = %s.record.id, "{msg}");
                        s.last_error = Some(msg);
                    }
                }
                Err(e) => {
                    tracing::warn!(session = %s.record.id, "reconcile failed: {e:#}");
                    s.last_error = Some(format!("{e:#}"));
                }
                Ok(()) => {}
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
                self.previews.stopped(&r.id);
                self.terminals.interrupted(&r.id).await;
                r.expired = true;
                self.save(r)?;
                s.warnings.push(format!(
                    "stopped after runtime.resources.timeout ({}); run `fortling up` to start again",
                    r.applied.runtime.resources.timeout
                ));
            }
            Some(SandboxInfo {
                state: SandboxState::Running,
                proxy,
                ..
            }) => {
                // A proxied sandbox whose proxy died, or that we have not yet
                // talked to since the daemon started: restart and reconfigure.
                if let Some(proxy) = proxy
                    && (!proxy.running || !self.egress.connected(&r.id).await)
                {
                    if !proxy.running {
                        tracing::info!(session = %r.id, "egress proxy not running: restarting it");
                        self.egress.forget(&r.id).await;
                        driver.start(&r.id).await?;
                    }
                    let p = self
                        .prepare(&r.id, &r.applied, &r.placeholders, Read::Background)
                        .await?
                        .ok_or_else(|| anyhow!("sandbox has a proxy but the spec needs none"))?;
                    self.push_egress(driver.as_ref(), &r.id, &r.applied, &p)
                        .await?;
                }
                s.last_error = None;
            }
            // Gone or stopped behind our back: bring it back to the applied spec.
            _ => {
                tracing::info!(session = %r.id, "sandbox missing or stopped: reconciling");
                let mut host = self.host_context(driver.as_ref()).await?;
                host.user_files = self.shared_dir(&r.id);
                let p = self
                    .prepare(&r.id, &r.applied, &r.placeholders, Read::Background)
                    .await?;
                let image = match &r.image {
                    // The image resolved at `up` is part of what was applied.
                    Some(i) => i.clone(),
                    // Records from before M5: resolve (and build) now.
                    None => {
                        let i = images::resolve(
                            driver.as_ref(),
                            &r.applied,
                            &self.catalog().catalog,
                            &self.versions,
                            &mut vec![],
                            &mut vec![],
                        )
                        .await?;
                        r.image = Some(i.clone());
                        self.save(r)?;
                        i
                    }
                };
                let desired = sandbox::build(
                    &r.id,
                    &r.spec_path,
                    &r.applied,
                    &host,
                    p.as_ref().map(|p| &p.plan),
                    &image,
                )?;
                self.apply_to_session(driver.as_ref(), &desired).await?;
                if let Some(p) = &p {
                    self.egress.forget(&r.id).await;
                    self.push_egress(driver.as_ref(), &r.id, &r.applied, p)
                        .await?;
                }
                self.resume_agent(r).await;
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
        let catalog = self.catalog().catalog;
        let resolved = self.user_settings().and_then(|settings| {
            let (_, repo, _) = fortling_spec::resolve(&text, r.profile.as_deref())?;
            let (_, full, _) = fortling_spec::resolve_for(
                &text,
                r.profile.as_deref(),
                Some(User {
                    settings: &settings,
                    catalog: &catalog,
                }),
            )?;
            Ok((repo, full))
        });
        let (repo_spec, spec) = match resolved {
            Ok(v) => v,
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
        let changes = fortling_policy::diff(r.approved(), &repo_spec);
        if changes.is_empty() {
            s.pending = None;
            return Ok(());
        }
        if fortling_policy::needs_approval(&changes) {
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
        // A different image or agent CLI means building and recreating: that
        // waits for `fortling up`, like other changes that restart the agent.
        let image = match &r.image {
            Some(i) if i.key == images::key(&spec, &catalog) => i.clone(),
            _ => {
                s.pending = Some(Pending {
                    reason: PendingReason::NeedsRestart,
                    changes,
                });
                return Ok(());
            }
        };
        let driver = self.driver(&r.driver)?;
        let mut host = self.host_context(driver.as_ref()).await?;
        host.user_files = self.shared_dir(&r.id);
        let prepared = match self
            .prepare(&r.id, &spec, &r.placeholders, Read::Background)
            .await
        {
            Err(e) if e.is::<NeedsStart>() => {
                // Applies at the next Start, which reads the keychain.
                s.pending = Some(Pending {
                    reason: PendingReason::NeedsRestart,
                    changes,
                });
                return Ok(());
            }
            other => other?,
        };
        let desired = sandbox::build(
            &r.id,
            &r.spec_path,
            &spec,
            &host,
            prepared.as_ref().map(|p| &p.plan),
            &image,
        )?;
        let tightens = changes.iter().any(|c| c.direction == Direction::Tighten);
        let in_place = match driver.inspect(&r.id).await? {
            Some(info) => {
                info.labels.get(LABEL_SPEC_DIGEST) == desired.sandbox.labels.get(LABEL_SPEC_DIGEST)
            }
            None => true,
        };
        // Tightening applies now even if it means recreating; neutral changes
        // that would restart the agent wait for `fortling up`.
        if !in_place && !tightens {
            s.pending = Some(Pending {
                reason: PendingReason::NeedsRestart,
                changes,
            });
            return Ok(());
        }
        // The note lists the allowed hosts and mounts.
        if let Some(dir) = &host.user_files {
            user_files::write_note(dir, &spec, &desired.sandbox)?;
        }
        let actions = self.apply_to_session(driver.as_ref(), &desired).await?;
        let id = s.record.id.clone();
        if let Some(p) = &prepared {
            self.push_egress(driver.as_ref(), &id, &spec, p).await?;
        } else {
            self.egress.forget(&id).await;
        }
        tracing::info!(session = %id, ?actions, "applied agent.yaml edit");
        s.record.applied = spec;
        s.record.approved = Some(repo_spec);
        s.record.placeholders = prepared.map(|p| p.plan.placeholders).unwrap_or_default();
        s.record.expired = false;
        self.save(&s.record)?;
        s.pending = None;
        s.warnings = desired.warnings;
        self.resume_agent(&s.record).await;
        Ok(())
    }
}

fn auth_status(
    store: &dyn SecretStore,
    settings: &UserSettings,
    catalog: &catalog::Catalog,
    name: &str,
    a: &catalog::Agent,
) -> fortling_api::AgentAuthStatus {
    let selected = settings.credential(catalog, name);
    let shown = selected.or(a.credentials.first());
    let pending = auth::unapproved(name, User { settings, catalog })
        .map(|u| u.hosts)
        .unwrap_or_default();
    fortling_api::AgentAuthStatus {
        agent: name.into(),
        label: a.label.clone(),
        credentials: a
            .credentials
            .iter()
            .map(|c| fortling_api::AuthCredential {
                id: c.id.clone(),
                label: c.label.clone(),
                env: c.env.clone(),
                how: c.how.clone(),
                stored: c
                    .keychain
                    .parse::<SecretRef>()
                    // Existence only: showing sign-in status must not read
                    // (or ask macOS for) the credential itself.
                    .is_ok_and(|r| store.exists(&r).unwrap_or(false)),
                hosts: c.hosts.clone(),
            })
            .collect(),
        selected: selected.map(|c| c.id.clone()),
        hosts: shown
            .map(|c| {
                c.hosts
                    .iter()
                    .filter(|h| !pending.contains(h))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
        pending_hosts: pending,
    }
}

/// Approval lines for credential hosts a catalog update adds.
fn catalog_changes(u: &auth::Unapproved) -> Vec<Change> {
    u.hosts
        .iter()
        .map(|h| Change {
            field: format!("agent catalog: {} sign-in ({})", u.agent, u.env),
            summary: format!("+ {h} (your credential would also be sent here)"),
            direction: Direction::Widen,
        })
        .collect()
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

fn egress_summary(spec: &ResolvedSpec) -> String {
    let e = &spec.network.egress;
    let hosts = if e.default == fortling_spec::model::EgressDefault::Allow {
        "all hosts (network.egress.default: allow)".to_string()
    } else if e.allow.is_empty() {
        "no hosts".to_string()
    } else {
        e.allow.join(", ")
    };
    let mut out = format!("egress proxy: allows {hosts}");
    if !spec.secrets.is_empty() {
        let names: Vec<&str> = spec.secrets.keys().map(String::as_str).collect();
        out.push_str(&format!("; secrets as placeholders: {}", names.join(", ")));
    }
    out
}

/// The host folder mounted at `/workspace`.
fn workspace_root(r: &Record) -> Option<PathBuf> {
    let dir = r.spec_path.parent()?;
    dir.join(&r.applied.workspace.mount).canonicalize().ok()
}

pub fn human_bytes(b: u64) -> String {
    const UNITS: [(&str, u64); 4] = [
        ("Ti", 1 << 40),
        ("Gi", 1 << 30),
        ("Mi", 1 << 20),
        ("Ki", 1 << 10),
    ];
    for (u, n) in UNITS {
        if b >= n && b.is_multiple_of(n) {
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
