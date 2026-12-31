//! Desktop backend: a thin client of the daemon's Unix socket. It holds no state
//! that agent.yaml or the daemon does not; closing the window detaches from the
//! agent, which keeps running in the daemon.
//!
//! Every command is listed in build.rs and granted to the windows' UI webviews
//! only (capabilities/default.json). Preview webviews get none (see preview.rs).

mod clipboard;
mod preview;
mod windows;

use fortling_api::files::{FilesReport, FilesUpdate, SharedFile};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use base64::Engine;
use fortling_api::agent::{self, AgentState, ServerMsg};
use fortling_api::{Change, NeedsApproval, SessionStatus, TermSize, UpRequest, UpResponse};
use fortling_client::{Client, Reply, error_from};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tauri::ipc::Channel;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use windows::{Project, Windows};

#[derive(Serialize)]
struct ResolvedView {
    #[serde(flatten)]
    resolved: fortling_spec::Resolved,
    warnings: Vec<String>,
}

/// The daemon's preview port, asked once.
#[derive(Default)]
struct PreviewPort(tokio::sync::Mutex<Option<u16>>);

impl PreviewPort {
    async fn get(&self) -> Result<u16, String> {
        let mut p = self.0.lock().await;
        if let Some(p) = *p {
            return Ok(p);
        }
        let v: fortling_api::Version = client()?
            .expect::<(), _>(fortling_client::Method::GET, "/v1/version", None)
            .await
            .map_err(|e| format!("{e:#}"))?;
        let port = v
            .preview_port
            .ok_or("the daemon's preview server is not running (see its log)")?;
        *p = Some(port);
        Ok(port)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewList {
    preview_port: u16,
    previews: Vec<fortling_api::Preview>,
}

#[tauri::command]
async fn preview_list(
    session: String,
    port: tauri::State<'_, PreviewPort>,
) -> Result<PreviewList, String> {
    let preview_port = port.get().await?;
    let previews = client()?
        .expect::<(), _>(
            fortling_client::Method::GET,
            &format!("/v1/sessions/{session}/previews"),
            None,
        )
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(PreviewList {
        preview_port,
        previews,
    })
}

#[tauri::command]
async fn preview_set_rewrite(
    session: String,
    port: u16,
    rewrite_host: bool,
) -> Result<fortling_api::Preview, String> {
    client()?
        .expect(
            fortling_client::Method::POST,
            &format!("/v1/sessions/{session}/previews/{port}"),
            Some(&fortling_api::PreviewSettings { rewrite_host }),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

// Async: creating a webview waits on the main thread, which a sync command
// would block.
#[tauri::command]
async fn preview_show(
    window: tauri::Window,
    url: String,
    bounds: preview::Bounds,
    port: tauri::State<'_, PreviewPort>,
) -> Result<(), String> {
    let preview_port = port.get().await?;
    let url = preview::parse(&url, preview_port)?;
    preview::show(&window, url, preview_port, bounds)
}

#[tauri::command]
async fn preview_bounds(window: tauri::Window, bounds: preview::Bounds) -> Result<(), String> {
    preview::set_bounds(&window, bounds)
}

#[tauri::command]
async fn preview_hide(window: tauri::Window) -> Result<(), String> {
    preview::hide(&window)
}

#[tauri::command]
async fn preview_reload(window: tauri::Window) -> Result<(), String> {
    preview::reload(&window)
}

#[tauri::command]
async fn preview_open_external(
    url: String,
    port: tauri::State<'_, PreviewPort>,
) -> Result<(), String> {
    let url = preview::parse(&url, port.get().await?)?;
    preview::open_external(&url)
}

/// Agent CLIs and versions; `latest` asks npm (through the daemon).
#[tauri::command]
async fn agents_list(latest: bool) -> Result<Vec<fortling_api::AgentInfo>, String> {
    let path = if latest {
        "/v1/agents?latest=1"
    } else {
        "/v1/agents"
    };
    client()?
        .expect::<(), _>(fortling_client::Method::GET, path, None)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Install the latest version of an agent CLI (minutes on first build).
#[tauri::command]
async fn agent_update(name: String) -> Result<fortling_api::AgentUpdated, String> {
    client()?
        .expect(
            fortling_client::Method::POST,
            &format!("/v1/agents/{name}/update"),
            Some(&fortling_api::AgentUpdate { version: None }),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Frontend diagnostics (src/boot.ts) to the app's stderr.
#[tauri::command]
fn ui_log(message: String) {
    let message: String = message.chars().take(4000).collect();
    eprintln!("[fortling ui] {message}");
}

/// The user's settings and agent catalog, as the daemon reads them.
fn user_settings_and_catalog() -> (
    fortling_spec::auth::UserSettings,
    fortling_spec::catalog::Loaded,
) {
    let state = fortling_client::paths::state_dir().ok();
    let settings = state
        .as_ref()
        .and_then(|d| std::fs::read(d.join("settings.json")).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let catalog = match &state {
        Some(d) => fortling_spec::catalog::Store::new(d).load(),
        None => fortling_spec::catalog::Loaded {
            catalog: fortling_spec::catalog::builtin().clone(),
            source: fortling_spec::catalog::Source::BuiltIn,
            local: vec![],
            warnings: vec![],
        },
    };
    (settings, catalog)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RepoCheck {
    /// The folder, canonical.
    dir: String,
    has_spec: bool,
}

/// Whether a folder exists and has an agent.yaml. Nothing is read from it.
#[tauri::command]
fn repo_check(repo: String) -> Result<RepoCheck, String> {
    let dir = std::fs::canonicalize(&repo).map_err(|e| format!("{repo}: {e}"))?;
    if !dir.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    Ok(RepoCheck {
        has_spec: dir.join(fortling_spec::SPEC_FILE_NAME).is_file(),
        dir: dir.display().to_string(),
    })
}

#[derive(Serialize)]
struct AgentChoice {
    name: String,
    label: String,
}

/// What a preset means, for choosing one.
#[derive(Serialize)]
struct PresetChoice {
    name: &'static str,
    /// Every internet host is reachable, not only the allowed ones.
    open: bool,
    isolation: String,
    timeout: String,
}

#[derive(Serialize)]
struct ImageChoice {
    image: &'static str,
    label: &'static str,
    /// The file in the repo that suggests it.
    marker: Option<&'static str>,
}

/// The person's choices for a new agent.yaml; what is not set is detected.
#[derive(Serialize, serde::Deserialize, Default)]
struct InitChoices {
    agent: Option<String>,
    preset: Option<String>,
    image: Option<String>,
    allow: Option<Vec<String>>,
    /// Name the repo's github.com repository in the file. Off unless chosen.
    #[serde(default)]
    github: Option<bool>,
    /// Edits made in Customize (the settings form), applied to the rendered
    /// file in order.
    #[serde(default)]
    changes: Vec<fortling_spec::settings::Change>,
}

#[derive(Serialize)]
struct InitPreview {
    /// All choices, detected ones filled in: send back to change or save.
    choices: InitChoices,
    /// What the file below says, Customize's edits included.
    agent: String,
    preset: String,
    image: String,
    allow: Vec<String>,
    /// Every catalog agent, preset and catalog image, to choose from.
    agents: Vec<AgentChoice>,
    presets: Vec<PresetChoice>,
    images: Vec<ImageChoice>,
    /// Stacks and frameworks found in the repo.
    detected: Vec<String>,
    /// `owner/name` of a github.com `origin` remote, to offer GitHub access.
    repository: Option<String>,
    /// Whether this host can have gVisor at all (macOS cannot, and runs the
    /// strict preset with container isolation).
    gvisor: bool,
    /// The starter agent.yaml, for review; pass back to `init_save`.
    text: String,
    /// It resolved (preset and sign-in included), for the plain-language summary.
    resolved: ResolvedView,
}

fn preset_choices() -> Vec<PresetChoice> {
    fortling_spec::presets::NAMES
        .into_iter()
        .map(|name| {
            let p = fortling_spec::presets::load(name).expect("built-in preset");
            let text = |ptr: &str| {
                p.pointer(ptr)
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            PresetChoice {
                name,
                open: text("/network/egress/default") == "allow",
                isolation: text("/runtime/isolation"),
                timeout: text("/runtime/resources/timeout"),
            }
        })
        .collect()
}

/// The starter agent.yaml `fortling init` would write with these choices
/// (default agent: Claude Code if the catalog has it, else its first). Nothing
/// is written.
fn init_render(dir: &std::path::Path, choices: InitChoices) -> Result<InitPreview, String> {
    use fortling_spec::init;
    let (_, loaded) = user_settings_and_catalog();
    let catalog = &loaded.catalog;
    let name = match choices.agent {
        Some(a) => a,
        None if catalog.agent("claude-code").is_some() => "claude-code".into(),
        None => catalog
            .agents
            .keys()
            .next()
            .cloned()
            .ok_or("the agent catalog has no agents")?,
    };
    let entry = catalog
        .agent(&name)
        .ok_or_else(|| format!("unknown agent '{name}'"))?;
    let detection = init::detect(dir);
    let found = init::Choices::detected(&detection);
    let chosen = init::Choices {
        preset: choices.preset.unwrap_or(found.preset),
        image: choices.image.unwrap_or(found.image),
        allow: choices.allow.unwrap_or(found.allow),
        github: choices.github.unwrap_or(found.github),
    }
    .checked()
    .map_err(|e| e.to_string())?;
    let text = init::render(&detection, &name, entry, &chosen).map_err(|e| e.to_string())?;
    let text =
        fortling_spec::settings::apply(&text, &choices.changes).map_err(|e| e.to_string())?;
    let (file, spec, _) = fortling_spec::resolve(&text, None).map_err(|e| e.to_string())?;
    // Never offer a file we would reject ourselves.
    let resolved = resolve_text(&text, None)
        .map_err(|e| format!("the generated agent.yaml failed validation (bug): {e}"))?;
    Ok(InitPreview {
        resolved,
        agents: catalog
            .agents
            .iter()
            .map(|(n, a)| AgentChoice {
                name: n.clone(),
                label: a.label.clone(),
            })
            .collect(),
        presets: preset_choices(),
        images: init::Stack::ALL
            .into_iter()
            .map(|s| ImageChoice {
                image: s.image(),
                label: s.label(),
                marker: detection.marker(s),
            })
            .collect(),
        detected: detection.labels(),
        repository: detection.github.clone(),
        gvisor: !cfg!(target_os = "macos"),
        agent: spec.agent.name,
        preset: file.preset,
        image: spec.runtime.image,
        allow: spec.network.egress.allow,
        choices: InitChoices {
            agent: Some(name),
            preset: Some(chosen.preset),
            image: Some(chosen.image),
            allow: Some(chosen.allow),
            github: Some(chosen.github),
            changes: choices.changes,
        },
        text,
    })
}

#[tauri::command]
fn init_preview(repo: String, choices: InitChoices) -> Result<InitPreview, String> {
    let path = spec_path_of(&repo)?;
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    init_render(path.parent().unwrap(), choices)
}

/// Write the starter shown by `init_preview`. It is rendered again here from
/// the same choices, not taken from the UI, and written only if it still
/// matches `text` (what the person reviewed) and no agent.yaml exists yet.
#[tauri::command]
fn init_save(repo: String, choices: InitChoices, text: String) -> Result<(), String> {
    use std::io::Write;
    let path = spec_path_of(&repo)?;
    let now = init_render(path.parent().unwrap(), choices)?;
    if now.text != text {
        return Err("the repository changed since agent.yaml was shown; review it again".into());
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => format!("{} already exists", path.display()),
            _ => format!("{}: {e}", path.display()),
        })?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What the app remembers between launches: recently opened projects, newest
/// first, and the ones open in a window, to reopen at launch.
#[derive(Serialize, serde::Deserialize, Default)]
struct Projects {
    #[serde(default)]
    open: Vec<Project>,
    #[serde(default)]
    recent: Vec<Project>,
    /// From before there were several windows: reopen the newest recent one.
    #[serde(default, skip_serializing)]
    reopen: bool,
}

impl Projects {
    fn to_reopen(&self) -> Vec<Project> {
        if self.open.is_empty() && self.reopen {
            self.recent.first().cloned().into_iter().collect()
        } else {
            self.open.clone()
        }
    }
}

const MAX_RECENT: usize = 8;

fn projects_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    use tauri::Manager;
    Ok(app
        .path()
        .app_config_dir()
        .map_err(|e| e.to_string())?
        .join("projects.json"))
}

fn projects_load(app: &tauri::AppHandle) -> Projects {
    projects_path(app)
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Write `p`, with the projects open in the windows now.
fn projects_store(app: &tauri::AppHandle, mut p: Projects) -> Result<(), String> {
    use tauri::Manager;
    if let Some(open) = app.state::<Windows>().open_projects() {
        p.open = open;
    }
    let path = projects_path(app)?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let body = serde_json::to_vec_pretty(&p).map_err(|e| e.to_string())?;
    std::fs::write(&path, body).map_err(|e| format!("{}: {e}", path.display()))
}

#[tauri::command]
fn projects_get(app: tauri::AppHandle) -> Projects {
    projects_load(&app)
}

/// The project this window had open when the app last ran.
#[tauri::command]
fn project_restore(window: tauri::Window, windows: tauri::State<'_, Windows>) -> Option<Project> {
    windows.project(window.label())
}

/// This window is about to show `repo` (none: it is empty). False if another
/// window shows it already: that one comes to the front instead.
#[tauri::command]
fn project_show(
    window: tauri::Window,
    windows: tauri::State<'_, Windows>,
    repo: Option<String>,
) -> bool {
    use tauri::Manager;
    // As project_opened gets it. A missing folder is reported when it is opened.
    let repo = repo.map(|r| match std::fs::canonicalize(&r) {
        Ok(dir) => dir.display().to_string(),
        Err(_) => r,
    });
    // The title tells windows apart in the Window menu and the task switcher.
    let title = repo
        .as_ref()
        .and_then(|r| Some(PathBuf::from(r).file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "fortling".into());
    if let Some(other) = windows.show(window.label(), repo) {
        if let Some(w) = window.app_handle().get_window(&other) {
            let _ = w.unminimize();
            let _ = w.set_focus();
        }
        return false;
    }
    let _ = window.set_title(&title);
    true
}

/// `repo` opened in this window with a valid agent.yaml: newest recent,
/// reopened at launch.
#[tauri::command]
fn project_opened(
    window: tauri::Window,
    windows: tauri::State<'_, Windows>,
    repo: String,
    profile: Option<String>,
) -> Result<(), String> {
    use tauri::Manager;
    let project = Project {
        repo,
        profile: profile.filter(|x| !x.is_empty()),
    };
    windows.set_project(window.label(), Some(project.clone()));
    let app = window.app_handle();
    let mut p = projects_load(app);
    p.recent.retain(|r| r.repo != project.repo);
    p.recent.insert(0, project);
    p.recent.truncate(MAX_RECENT);
    projects_store(app, p)
}

/// This window's project was closed: don't reopen it at launch. `forget`: also
/// drop `repo` from the recent list (it moved, or lost its agent.yaml).
#[tauri::command]
fn project_closed(
    window: tauri::Window,
    windows: tauri::State<'_, Windows>,
    forget: Option<String>,
) -> Result<(), String> {
    use tauri::Manager;
    windows.set_project(window.label(), None);
    let app = window.app_handle();
    let mut p = projects_load(app);
    if let Some(repo) = forget {
        p.recent.retain(|r| r.repo != repo);
    }
    projects_store(app, p)
}

/// Every session the daemon knows, to show which projects are running.
#[tauri::command]
async fn sessions_list() -> Result<Vec<SessionStatus>, String> {
    client()?
        .expect::<(), _>(fortling_client::Method::GET, "/v1/sessions", None)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Stop a session's sandbox (kept; Start runs it again).
#[tauri::command]
async fn session_stop(session: String) -> Result<SessionStatus, String> {
    if session.is_empty()
        || !session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err("invalid session id".into());
    }
    client()?
        .expect::<(), _>(
            fortling_client::Method::POST,
            &format!("/v1/sessions/{session}/stop"),
            None,
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

/// The standard menu, with New Window, Open Project… and Close Project at the
/// top of File. The project items send a `menu` event (the item's id) to the UI
/// of the active window.
fn app_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    let menu = Menu::default(app)?;
    let new = MenuItem::with_id(
        app,
        "new-window",
        "New Window",
        true,
        Some("CmdOrCtrl+Shift+N"),
    )?;
    let open = MenuItem::with_id(
        app,
        "open-project",
        "Open Project…",
        true,
        Some("CmdOrCtrl+O"),
    )?;
    let close = MenuItem::with_id(app, "close-project", "Close Project", true, None::<&str>)?;
    let file = menu.items()?.into_iter().find_map(|i| {
        i.as_submenu()
            .filter(|s| s.text().is_ok_and(|t| t == "File"))
            .cloned()
    });
    match file {
        Some(file) => {
            file.prepend_items(&[&new, &open, &close, &PredefinedMenuItem::separator(app)?])?
        }
        // Linux: the default menu has no File menu.
        None => menu.prepend(&Submenu::with_items(
            app,
            "File",
            true,
            &[&new, &open, &close],
        )?)?,
    }
    Ok(menu)
}

#[tauri::command]
fn resolve_spec(repo: String, profile: Option<String>) -> Result<ResolvedView, String> {
    let path = PathBuf::from(repo).join(fortling_spec::SPEC_FILE_NAME);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    resolve_text(&text, profile.as_deref())
}

/// Resolve agent.yaml text as the daemon will apply it.
fn resolve_text(text: &str, profile: Option<&str>) -> Result<ResolvedView, String> {
    // As the daemon will apply it: with the user's agent sign-in (M5.5) from
    // the agent catalog in use (M5.6).
    let (settings, catalog) = user_settings_and_catalog();
    let (resolved, _, mut warnings) = fortling_spec::resolve_for(
        text,
        profile,
        Some(fortling_spec::auth::User {
            settings: &settings,
            catalog: &catalog.catalog,
        }),
    )
    .map_err(|e| e.to_string())?;
    warnings.extend(catalog.warnings);
    Ok(ResolvedView { resolved, warnings })
}

/// Each catalog agent's sign-in, from the daemon.
#[tauri::command]
async fn auth_list() -> Result<Vec<fortling_api::AgentAuthStatus>, String> {
    client()?
        .expect::<(), _>(fortling_client::Method::GET, "/v1/auth", None)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// The user's shared files (D80), and what each would share now.
#[tauri::command]
async fn files_list() -> Result<FilesReport, String> {
    client()?
        .expect::<(), _>(fortling_client::Method::GET, "/v1/files", None)
        .await
        .map_err(|e| format!("{e:#}"))
}

/// What a changed list would share. Saves nothing.
#[tauri::command]
async fn files_check(files: Vec<SharedFile>) -> Result<FilesReport, String> {
    client()?
        .expect(
            fortling_client::Method::POST,
            "/v1/files/check",
            Some(&FilesUpdate { files }),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

#[tauri::command]
async fn files_save(files: Vec<SharedFile>) -> Result<FilesReport, String> {
    client()?
        .expect(
            fortling_client::Method::PUT,
            "/v1/files",
            Some(&FilesUpdate { files }),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

/// GitHub's new fine-grained token page, filled in for `repository`. GitHub
/// cannot preselect the repository itself.
fn github_token_page(repository: &str) -> Result<String, String> {
    let (owner, name) = repository
        .split_once('/')
        .filter(|_| fortling_spec::model::valid_repository(repository))
        .ok_or_else(|| format!("'{repository}' is not an owner/name repository"))?;
    // GitHub allows 40 characters; repository names are ASCII.
    let token: String = format!("fortling-{name}").chars().take(40).collect();
    Ok(format!(
        "https://github.com/settings/personal-access-tokens/new?name={token}&target_name={owner}\
         &expires_in=30&contents=write&pull_requests=write&issues=write&actions=read"
    ))
}

/// Open that page in the system browser. The UI names only a repository.
#[tauri::command]
fn github_open_token_page(repository: String) -> Result<(), String> {
    let url: tauri::Url = github_token_page(&repository)?
        .parse()
        .map_err(|e| format!("{e}"))?;
    preview::open_external(&url)
}

/// The github.com repository of the project's `origin` remote, to offer it.
#[tauri::command]
fn github_origin(repo: String) -> Result<Option<String>, String> {
    let path = spec_path_of(&repo)?;
    let dir = path.parent().ok_or("agent.yaml has no folder")?;
    Ok(fortling_spec::init::detect(dir).github)
}

/// The user's GitHub connection for `repository` (`owner/name`).
#[tauri::command]
async fn github_status(repository: String) -> Result<fortling_api::GithubStatus, String> {
    client()?
        .expect::<(), _>(
            fortling_client::Method::GET,
            &github_path(&repository)?,
            None,
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Connect or disconnect `repository`; a new token goes to the daemon, which
/// writes it to the keychain. The value is never logged.
#[tauri::command]
async fn github_connect(
    repository: String,
    connected: bool,
    value: Option<String>,
) -> Result<fortling_api::GithubStatus, String> {
    client()?
        .expect(
            fortling_client::Method::PUT,
            &github_path(&repository)?,
            Some(&fortling_api::GithubUpdate { connected, value }),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

/// Checked first: the name comes from agent.yaml and goes into a URL.
fn github_path(repository: &str) -> Result<String, String> {
    if !fortling_spec::model::valid_repository(repository) {
        return Err(format!("'{repository}' is not an owner/name repository"));
    }
    Ok(format!("/v1/github/{repository}"))
}

/// Store a credential (the daemon writes it to the keychain) and use it for
/// `agent`. The value is never logged.
#[tauri::command]
async fn auth_connect(
    agent: String,
    credential: String,
    value: Option<String>,
) -> Result<fortling_api::AgentAuthStatus, String> {
    client()?
        .expect(
            fortling_client::Method::PUT,
            &format!("/v1/auth/{agent}"),
            Some(&fortling_api::AuthUpdate {
                credential: Some(credential),
                value,
            }),
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

/// The session log (M6), newest last; `category` filters (command, file,
/// network, secret, blocked, warning).
#[tauri::command]
async fn session_log(
    session: String,
    tail: Option<usize>,
    category: Option<String>,
) -> Result<Vec<serde_json::Value>, String> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !ok(&session) || category.as_deref().is_some_and(|c| !ok(c)) {
        return Err("bad session or category".into());
    }
    let filter = category.map(|c| format!("&type={c}")).unwrap_or_default();
    client()?
        .expect::<(), _>(
            fortling_client::Method::GET,
            &format!(
                "/v1/sessions/{session}/log?tail={}{filter}",
                tail.unwrap_or(500).min(5000)
            ),
            None,
        )
        .await
        .map_err(|e| format!("{e:#}"))
}

#[derive(Serialize)]
struct AllowPreview {
    /// The host as it will be written.
    host: String,
    /// agent.yaml as it is now; pass back to `allow_host_save`.
    before: String,
    diff: Vec<fortling_spec::edit::DiffLine>,
}

fn spec_path_of(repo: &str) -> Result<PathBuf, String> {
    let dir = std::fs::canonicalize(repo).map_err(|e| format!("{repo}: {e}"))?;
    Ok(dir.join(fortling_spec::SPEC_FILE_NAME))
}

/// "Allow this host": the one-line edit to agent.yaml, for review. Nothing is written.
#[tauri::command]
fn allow_host_preview(
    repo: String,
    profile: Option<String>,
    host: String,
) -> Result<AllowPreview, String> {
    let path = spec_path_of(&repo)?;
    let before = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let profile = profile.filter(|p| !p.is_empty());
    let after = fortling_spec::edit::allow_host(&before, &host, profile.as_deref())
        .map_err(|e| e.to_string())?;
    Ok(AllowPreview {
        host: host.trim().trim_end_matches('.').to_ascii_lowercase(),
        diff: fortling_spec::edit::diff(&before, &after, 2),
        before,
    })
}

/// Write the edit shown by `allow_host_preview`, if agent.yaml still reads
/// `before`. The edit is recomputed here, not taken from the UI.
#[tauri::command]
fn allow_host_save(
    repo: String,
    profile: Option<String>,
    host: String,
    before: String,
) -> Result<(), String> {
    let path = spec_path_of(&repo)?;
    let profile = profile.filter(|p| !p.is_empty());
    let after = fortling_spec::edit::allow_host(&before, &host, profile.as_deref())
        .map_err(|e| e.to_string())?;
    fortling_client::spec_file::write_if_unchanged(&path, &before, &after)
        .map_err(|e| format!("{e:#}"))
}

/// What the settings form (M7) is built from.
#[derive(Serialize)]
struct SettingsView {
    /// The JSON Schema the form is generated from.
    schema: serde_json::Value,
    /// agent.yaml as it is now; pass back to `settings_save`.
    text: String,
    /// agent.yaml parsed, or `None` when it does not validate (`problem` says why).
    file: Option<serde_json::Value>,
    problem: Option<String>,
    /// The resolved spec for `profile`, with the layer that set each value.
    resolved: Option<ResolvedView>,
}

#[tauri::command]
fn settings_load(repo: String, profile: Option<String>) -> Result<SettingsView, String> {
    let path = spec_path_of(&repo)?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    settings_view(text, profile)
}

/// The settings form for a new agent.yaml that is not written yet (Customize).
#[tauri::command]
fn settings_draft(text: String, profile: Option<String>) -> Result<SettingsView, String> {
    settings_view(text, profile)
}

fn settings_view(text: String, profile: Option<String>) -> Result<SettingsView, String> {
    let schema = serde_json::from_str(fortling_spec::SCHEMA_JSON).map_err(|e| e.to_string())?;
    let profile = profile.filter(|p| !p.is_empty());
    let (file, problem) = match fortling_spec::load::parse_and_validate(&text) {
        Ok(f) => (Some(f.raw), None),
        Err(e) => (None, Some(e.to_string())),
    };
    let resolved = file
        .as_ref()
        .and_then(|_| resolve_text(&text, profile.as_deref()).ok());
    Ok(SettingsView {
        schema,
        text,
        file,
        problem,
        resolved,
    })
}

#[derive(Serialize)]
struct SettingsPreview {
    diff: Vec<fortling_spec::edit::DiffLine>,
}

/// The agent.yaml diff `changes` would make to `before`. Nothing is written.
#[tauri::command]
fn settings_preview(
    before: String,
    changes: Vec<fortling_spec::settings::Change>,
) -> Result<SettingsPreview, String> {
    let after = fortling_spec::settings::apply(&before, &changes).map_err(|e| e.to_string())?;
    Ok(SettingsPreview {
        diff: fortling_spec::edit::diff(&before, &after, 2),
    })
}

/// Apply `changes` to agent.yaml if it still reads `before` (the text the
/// diff was shown for). The edit is recomputed here.
#[tauri::command]
fn settings_save(
    repo: String,
    before: String,
    changes: Vec<fortling_spec::settings::Change>,
) -> Result<(), String> {
    let path = spec_path_of(&repo)?;
    let after = fortling_spec::settings::apply(&before, &changes).map_err(|e| e.to_string())?;
    fortling_client::spec_file::write_if_unchanged(&path, &before, &after)
        .map_err(|e| format!("{e:#}"))
}

/// The daemon's client. It starts the daemon if none is running, with the
/// `fortling` binary shipped next to the app's own (D71).
fn client() -> Result<Client, String> {
    let socket = fortling_client::paths::socket().map_err(|e| format!("{e:#}"))?;
    let app = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(Client::new(socket).start_with(app.with_file_name("fortling")))
}

#[derive(Serialize)]
struct DaemonStatus {
    daemon: String,
    app: &'static str,
}

/// The running daemon's version and the app's. They differ after an update,
/// until the daemon restarts.
#[tauri::command]
async fn daemon_status() -> Result<DaemonStatus, String> {
    let v = client()?.version().await.map_err(|e| format!("{e:#}"))?;
    Ok(DaemonStatus {
        daemon: v.version,
        app: env!("CARGO_PKG_VERSION"),
    })
}

/// Replace the running daemon with the installed one. Only at the person's
/// request: it ends running agents' terminals (D36).
#[tauri::command]
async fn daemon_restart(port: tauri::State<'_, PreviewPort>) -> Result<DaemonStatus, String> {
    client()?.shutdown().await.map_err(|e| format!("{e:#}"))?;
    *port.0.lock().await = None;
    daemon_status().await
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum OpenResult {
    Ready {
        session: Box<SessionStatus>,
        actions: Vec<String>,
        warnings: Vec<String>,
    },
    /// Widening changes: show them; call again with `approve: digest` if the
    /// person accepts.
    NeedsApproval {
        changes: Vec<Change>,
        digest: String,
    },
    /// The folder has no agent.yaml (deleted since it was opened): offer one.
    NoSpec,
}

/// `fortling up` for a repository folder.
#[tauri::command]
async fn open_repo(
    repo: String,
    profile: Option<String>,
    approve: Option<String>,
) -> Result<OpenResult, String> {
    let dir = std::fs::canonicalize(&repo).map_err(|e| format!("{repo}: {e}"))?;
    let spec_path = dir.join(fortling_spec::SPEC_FILE_NAME);
    if !spec_path.is_file() {
        return Ok(OpenResult::NoSpec);
    }
    let req = UpRequest {
        spec_path,
        profile: profile.filter(|p| !p.is_empty()),
        approve,
    };
    let reply = client()?
        .call::<_, UpResponse>(fortling_client::Method::POST, "/v1/up", Some(&req))
        .await
        .map_err(|e| format!("{e:#}"))?;
    match reply {
        Reply::Ok(r) => Ok(OpenResult::Ready {
            session: Box::new(r.session),
            actions: r.actions,
            warnings: r.warnings,
        }),
        Reply::Status(s, body) if s.as_u16() == 409 => {
            let n: NeedsApproval = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            Ok(OpenResult::NeedsApproval {
                changes: n.changes,
                digest: n.digest,
            })
        }
        Reply::Status(s, body) => Err(format!("{:#}", error_from(s, &body))),
    }
}

/// Events for the frontend's terminal, in order.
#[derive(Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum TermEvent {
    Attached {
        state: AgentState,
    },
    /// Terminal output, base64.
    Output {
        data: String,
    },
    Started {
        state: AgentState,
    },
    Exited {
        code: Option<i64>,
    },
    Error {
        message: String,
    },
    /// The connection ended; the frontend may reattach.
    Closed,
}

enum TermCmd {
    Input(Vec<u8>),
    Resize(TermSize),
    Restart,
    Detach,
}

#[derive(Default)]
struct Terminals {
    next: AtomicU32,
    handles: Mutex<HashMap<u32, Attached>>,
}

struct Attached {
    /// Label of the window that shows it.
    window: String,
    tx: mpsc::UnboundedSender<TermCmd>,
}

impl Terminals {
    fn send(&self, handle: u32, cmd: TermCmd) -> Result<(), String> {
        let handles = self.handles.lock().unwrap();
        handles
            .get(&handle)
            .and_then(|t| t.tx.send(cmd).ok())
            .ok_or_else(|| "terminal is not attached".to_string())
    }

    /// A window is gone, without its page saying goodbye: detach its terminals,
    /// or their connections would last until the app quits.
    fn window_closed(&self, window: &str) {
        self.handles.lock().unwrap().retain(|_, t| {
            if t.window == window {
                let _ = t.tx.send(TermCmd::Detach);
            }
            t.window != window
        });
    }
}

/// Session ids go into request paths.
fn check_session(session: &str) -> Result<(), String> {
    if session
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        Ok(())
    } else {
        Err("invalid session id".into())
    }
}

/// Attach to a session's agent terminal. Returns a handle for input, resize,
/// restart and detach; events arrive on `on_event`.
#[tauri::command]
async fn terminal_attach(
    window: tauri::Window,
    terms: tauri::State<'_, Terminals>,
    session: String,
    cols: u16,
    rows: u16,
    on_event: Channel<TermEvent>,
) -> Result<u32, String> {
    check_session(&session)?;
    let ws = client()?
        .websocket(&format!("/v1/sessions/{session}/agent"))
        .await
        .map_err(|e| format!("{e:#}"))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let attach = agent::Attach {
        size: Some(TermSize { cols, rows }),
    };
    ws_tx
        .send(Message::Text(
            serde_json::to_string(&attach).unwrap().into(),
        ))
        .await
        .map_err(|e| e.to_string())?;

    let handle = terms.next.fetch_add(1, Ordering::SeqCst) + 1;
    let (tx, mut rx) = mpsc::unbounded_channel();
    terms.handles.lock().unwrap().insert(
        handle,
        Attached {
            window: window.label().into(),
            tx,
        },
    );

    tokio::spawn(async move {
        let b64 = base64::engine::general_purpose::STANDARD;
        loop {
            tokio::select! {
                msg = ws_rx.next() => {
                    let ev = match msg {
                        Some(Ok(Message::Binary(b))) if b.is_empty() => continue,
                        Some(Ok(Message::Binary(b))) => TermEvent::Output { data: b64.encode(&b) },
                        Some(Ok(Message::Text(t))) => match serde_json::from_str::<ServerMsg>(&t) {
                            Ok(ServerMsg::Attached(state)) => TermEvent::Attached { state },
                            Ok(ServerMsg::Started(state)) => TermEvent::Started { state },
                            Ok(ServerMsg::Exited { code }) => TermEvent::Exited { code },
                            Ok(ServerMsg::Error(message)) => TermEvent::Error { message },
                            Err(_) => continue,
                        },
                        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                        Some(Ok(_)) => continue,
                    };
                    if on_event.send(ev).is_err() {
                        break;
                    }
                }
                cmd = rx.recv() => {
                    let msg = match cmd {
                        Some(TermCmd::Input(data)) => Message::Binary(data.into()),
                        Some(TermCmd::Resize(size)) => text(&agent::ClientMsg::Resize(size)),
                        Some(TermCmd::Restart) => text(&agent::ClientMsg::Restart),
                        Some(TermCmd::Detach) | None => {
                            let _ = ws_tx.close().await;
                            break;
                        }
                    };
                    if ws_tx.send(msg).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = on_event.send(TermEvent::Closed);
    });
    Ok(handle)
}

fn text(m: &agent::ClientMsg) -> Message {
    Message::Text(serde_json::to_string(m).unwrap().into())
}

#[tauri::command]
fn terminal_input(
    terms: tauri::State<'_, Terminals>,
    handle: u32,
    data: Vec<u8>,
) -> Result<(), String> {
    terms.send(handle, TermCmd::Input(data))
}

#[tauri::command]
fn terminal_resize(
    terms: tauri::State<'_, Terminals>,
    handle: u32,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    terms.send(handle, TermCmd::Resize(TermSize { cols, rows }))
}

#[tauri::command]
fn terminal_restart(terms: tauri::State<'_, Terminals>, handle: u32) -> Result<(), String> {
    terms.send(handle, TermCmd::Restart)
}

/// Stop showing the terminal. The agent keeps running in the daemon.
#[tauri::command]
fn terminal_detach(terms: tauri::State<'_, Terminals>, handle: u32) -> Result<(), String> {
    let t = terms.handles.lock().unwrap().remove(&handle);
    if let Some(t) = t {
        let _ = t.tx.send(TermCmd::Detach);
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum Pasted {
    /// Copied files, for `attach_paths`; nothing was sent yet.
    Files {
        paths: Vec<PathBuf>,
    },
    /// The image is in the sandbox.
    Image {
        attachment: fortling_api::attach::Attachment,
    },
    Neither,
}

/// Paste what is on the clipboard besides text (D74): name the copied files,
/// or copy the image into the session's sandbox. The UI calls it only when the
/// person pastes; an image goes straight to the daemon, not through the webview.
#[tauri::command]
async fn paste_clipboard(session: String, has_text: bool) -> Result<Pasted, String> {
    check_session(&session)?;
    let content = tauri::async_runtime::spawn_blocking(move || clipboard::read(!has_text))
        .await
        .map_err(|e| e.to_string())??;
    let data = match content {
        clipboard::Content::Files(paths) => return Ok(Pasted::Files { paths }),
        clipboard::Content::Neither => return Ok(Pasted::Neither),
        clipboard::Content::Image(data) => data,
    };
    if data.len() as u64 > fortling_api::attach::MAX_FILE {
        return Err(format!(
            "the image is larger than {} MB",
            fortling_api::attach::MAX_FILE >> 20
        ));
    }
    let file = fortling_client::attach::Entry {
        path: "screenshot.png".into(),
        data: Some(data),
    };
    let mut done = client()?
        .attach(&session, &[file])
        .await
        .map_err(|e| format!("{e:#}"))?;
    let attachment = done.pop().ok_or("incomplete reply")?;
    Ok(Pasted::Image { attachment })
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum AttachResult {
    /// The files' sandbox paths, ready to paste into the terminal.
    Attached {
        typed: String,
        /// What was left out of folders.
        notes: Vec<String>,
        /// A folder was copied: later changes are not shared.
        folder: bool,
    },
    /// Nothing was copied; call again with `allow_credentials` if the person agrees.
    MayHoldCredentials { names: Vec<String> },
}

/// Give the agent the files and folders the person dropped, pasted or chose (D74).
#[tauri::command]
async fn attach_paths(
    session: String,
    paths: Vec<PathBuf>,
    allow_credentials: bool,
) -> Result<AttachResult, String> {
    use fortling_client::attach::{Sent, typed};
    check_session(&session)?;
    let sent = client()?
        .send_paths(&session, &paths, allow_credentials)
        .await
        .map_err(|e| format!("{e:#}"))?;
    Ok(match sent {
        Sent::Done {
            paths,
            notes,
            folder,
        } => AttachResult::Attached {
            notes,
            folder,
            typed: paths
                .iter()
                .map(|p| typed(p))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("{e:#}"))?
                .join(" "),
        },
        Sent::MayHoldCredentials(names) => AttachResult::MayHoldCredentials { names },
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Terminals::default())
        .manage(PreviewPort::default())
        .menu(app_menu)
        .on_menu_event(|app, event| {
            use tauri::{Emitter, Manager};
            let windows = app.state::<Windows>();
            match event.id().as_ref() {
                "new-window" => {
                    if let Err(e) = windows.open_new(app) {
                        eprintln!("[fortling] cannot open a window: {e}");
                    }
                }
                id @ ("open-project" | "close-project") => {
                    if let Some(label) = windows.active() {
                        let _ = app.emit_to(label, "menu", id);
                    }
                }
                _ => {}
            }
        })
        .on_window_event(|window, event| {
            use tauri::{Manager, WindowEvent};
            let app = window.app_handle();
            let windows = app.state::<Windows>();
            match event {
                WindowEvent::Focused(true) => windows.focused(window.label()),
                // Only when the person closes this window. Quitting closes them
                // all without this event, so all are reopened at launch.
                WindowEvent::CloseRequested { .. } => {
                    if windows.close(window.label()) {
                        let _ = projects_store(app, projects_load(app));
                    }
                }
                WindowEvent::Destroyed => app.state::<Terminals>().window_closed(window.label()),
                _ => {}
            }
        })
        // The windows are created here, not from tauri.conf.json (`create: false`):
        // how many there are depends on the last run.
        .setup(|app| {
            use tauri::Manager;
            app.manage(Windows::new(&app.path().app_config_dir()?));
            let app = app.handle();
            app.state::<Windows>()
                .restore(app, projects_load(app).to_reopen())?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ui_log,
            daemon_status,
            daemon_restart,
            agents_list,
            agent_update,
            auth_list,
            auth_connect,
            files_list,
            files_check,
            files_save,
            github_origin,
            github_open_token_page,
            github_status,
            github_connect,
            resolve_spec,
            repo_check,
            init_preview,
            init_save,
            projects_get,
            project_restore,
            project_show,
            project_opened,
            project_closed,
            sessions_list,
            session_stop,
            open_repo,
            session_log,
            allow_host_preview,
            allow_host_save,
            settings_load,
            settings_draft,
            settings_preview,
            settings_save,
            terminal_attach,
            terminal_input,
            terminal_resize,
            terminal_restart,
            terminal_detach,
            paste_clipboard,
            attach_paths,
            preview_list,
            preview_set_rewrite,
            preview_show,
            preview_bounds,
            preview_hide,
            preview_reload,
            preview_open_external,
        ])
        .run(tauri::generate_context!())
        .expect("error while running fortling app");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn init_choices_are_rendered_and_detected_ones_filled_in() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/nextjs-sample");
        let p = init_render(&dir, InitChoices::default()).unwrap();
        assert_eq!(p.preset, "standard");
        assert_eq!(p.image, "base/node-24");
        assert_eq!(p.allow, ["registry.npmjs.org"]);
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(
            v["images"][0],
            json!({"image": "base/node-24", "label": "Node.js", "marker": "package.json"})
        );
        assert_eq!(
            v["presets"][0],
            json!({"name": "strict", "open": false, "isolation": "gvisor", "timeout": "2h"})
        );

        // What the UI sends back.
        let choices: InitChoices = serde_json::from_value(
            json!({"agent": "codex", "preset": "open", "image": "base/go-1.25", "allow": ["GitHub.com"]}),
        )
        .unwrap();
        let p = init_render(&dir, choices).unwrap();
        assert_eq!(p.allow, ["github.com"]);
        assert!(p.text.contains("preset: open"), "{}", p.text);
        assert!(p.text.contains("image: base/go-1.25"), "{}", p.text);
        let bad = InitChoices {
            allow: Some(vec!["a b".into()]),
            ..Default::default()
        };
        assert!(
            init_render(&dir, bad)
                .err()
                .unwrap()
                .contains("not a host name")
        );
    }

    #[test]
    fn the_token_page_is_filled_in_for_the_repository() {
        let url = github_token_page("octo/demo").unwrap();
        assert!(
            url.starts_with("https://github.com/settings/personal-access-tokens/new?"),
            "{url}"
        );
        for want in ["name=fortling-demo&", "target_name=octo&", "contents=write"] {
            assert!(url.contains(want), "{want}: {url}");
        }
        assert!(github_token_page("octo/demo&x=1").is_err());
    }

    fn sample() -> PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/nextjs-sample")
    }

    fn choices(v: serde_json::Value) -> InitChoices {
        serde_json::from_value(v).unwrap()
    }

    /// agent.yaml deleted while the project is open: Start says so in a form
    /// the UI can act on (it offers a new one), without asking the daemon.
    #[test]
    fn start_without_an_agent_yaml_is_not_an_error() {
        let repo = sample().display().to_string();
        let r = tauri::async_runtime::block_on(open_repo(repo, None, None)).unwrap();
        assert_eq!(serde_json::to_value(r).unwrap(), json!({"kind": "noSpec"}));
        // A missing folder still is.
        assert!(
            tauri::async_runtime::block_on(open_repo("/nonexistent/x".into(), None, None)).is_err()
        );
    }

    #[test]
    fn customize_edits_are_part_of_the_draft() {
        let p = init_render(
            &sample(),
            choices(json!({"preset": "strict", "changes": [
                {"path": ["runtime", "resources", "memory"], "value": "8Gi"},
                {"path": ["runtime", "image"], "value": "ghcr.io/me/dev:1"},
                {"path": ["network", "egress", "allow"], "value": ["github.com"]},
            ]})),
        )
        .unwrap();
        // The dialog shows what the file says, not what was chosen before.
        assert_eq!(p.preset, "strict");
        assert_eq!(p.image, "ghcr.io/me/dev:1");
        assert_eq!(p.allow, ["github.com"]);
        assert!(p.text.contains("    memory: 8Gi"), "{}", p.text);
        assert!(p.text.contains("# Generated by `fortling init`"));
        assert_eq!(
            p.resolved.resolved.value["runtime"]["resources"]["memory"],
            "8Gi"
        );

        // Sent back as the UI does, it renders the same file: what init_save
        // compares.
        let echoed = choices(serde_json::to_value(&p.choices).unwrap());
        assert_eq!(init_render(&sample(), echoed).unwrap().text, p.text);
    }

    #[test]
    fn customize_can_follow_the_preset_or_name_an_agent_outside_the_catalog() {
        let p = init_render(
            &sample(),
            choices(json!({"image": "base/go-1.25", "changes": [
                {"path": ["runtime", "image"], "value": null},
                {"path": ["agent", "name"], "value": "custom"},
            ]})),
        )
        .unwrap();
        assert_eq!(p.image, "base/node-24");
        assert_eq!(p.agent, "custom");
        let echoed = choices(serde_json::to_value(&p.choices).unwrap());
        assert_eq!(init_render(&sample(), echoed).unwrap().text, p.text);
    }

    #[test]
    fn invalid_customize_edits_are_refused() {
        let e = init_render(
            &sample(),
            choices(json!({"changes": [{"path": ["runtime", "isolation"], "value": "none"}]})),
        )
        .err()
        .unwrap();
        assert!(e.contains("isolation"), "{e}");
    }

    #[test]
    fn settings_can_show_a_draft() {
        let text = init_render(&sample(), InitChoices::default()).unwrap().text;
        let v = settings_view(text.clone(), None).unwrap();
        assert_eq!(v.text, text);
        assert_eq!(v.file.unwrap()["runtime"]["image"], "base/node-24");
        assert!(v.problem.is_none() && v.resolved.is_some());
        let v = settings_view("version: 1\nbogus: 1\n".into(), None).unwrap();
        assert!(v.file.is_none() && v.resolved.is_none());
        assert!(v.problem.unwrap().contains("bogus"));
    }

    #[test]
    fn projects_from_before_several_windows_are_reopened() {
        let load = |v| serde_json::from_value::<Projects>(v).unwrap();
        let recent = json!([{"repo": "/x", "profile": "ci"}, {"repo": "/y", "profile": null}]);
        let old = load(json!({"reopen": true, "recent": recent}));
        assert_eq!(old.to_reopen(), old.recent[..1]);
        assert!(
            load(json!({"reopen": false, "recent": recent}))
                .to_reopen()
                .is_empty()
        );
        let new = load(json!({"open": recent, "recent": []}));
        assert_eq!(new.to_reopen().len(), 2);
        // Written without the old field, so closing every project sticks.
        assert!(serde_json::to_value(old).unwrap().get("reopen").is_none());
    }

    #[test]
    fn closing_a_window_detaches_only_its_terminals() {
        let terms = Terminals::default();
        let attach = |handle, window: &str| {
            let (tx, rx) = mpsc::unbounded_channel();
            let window = window.into();
            let t = Attached { window, tx };
            terms.handles.lock().unwrap().insert(handle, t);
            rx
        };
        let (mut a, mut b) = (attach(1, "main"), attach(2, "main-2"));
        terms.window_closed("main-2");
        assert!(matches!(b.try_recv(), Ok(TermCmd::Detach)));
        assert!(a.try_recv().is_err());
        assert!(terms.send(1, TermCmd::Restart).is_ok());
        assert!(terms.send(2, TermCmd::Restart).is_err());
    }

    // These shapes are what src/lib/backend.ts expects.
    #[test]
    fn events_match_the_frontend_types() {
        let state = AgentState {
            command: vec!["claude".into()],
            running: false,
            exit_code: Some(0),
        };
        let v = |e: TermEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            v(TermEvent::Attached {
                state: state.clone()
            }),
            json!({"type": "attached", "state": {"command": ["claude"], "running": false, "exit_code": 0}})
        );
        assert_eq!(
            v(TermEvent::Output {
                data: "aGk=".into()
            }),
            json!({"type": "output", "data": "aGk="})
        );
        assert_eq!(
            v(TermEvent::Exited { code: None }),
            json!({"type": "exited", "code": null})
        );
        assert_eq!(v(TermEvent::Closed), json!({"type": "closed"}));
        let r = serde_json::to_value(OpenResult::NeedsApproval {
            changes: vec![],
            digest: "d".into(),
        })
        .unwrap();
        assert_eq!(
            r,
            json!({"kind": "needsApproval", "changes": [], "digest": "d"})
        );
    }
}
