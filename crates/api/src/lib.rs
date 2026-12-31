//! The daemon's API: HTTP/JSON and WebSocket over a Unix socket.
//!
//! | Method | Path                          | Body / protocol            |
//! |--------|-------------------------------|----------------------------|
//! | GET    | /v1/version                   | → [`Version`]              |
//! | POST   | /v1/shutdown                  | → `null`; the daemon exits |
//! | POST   | /v1/up                        | [`UpRequest`] → [`UpResponse`], or 409 [`NeedsApproval`] |
//! | GET    | /v1/sessions                  | → `Vec<`[`SessionStatus`]`>` |
//! | GET    | /v1/sessions/{id}             | → [`SessionStatus`]        |
//! | POST   | /v1/sessions/{id}/stop        | → [`SessionStatus`]        |
//! | POST   | /v1/sessions/{id}/down        | → [`DownResponse`] (`?purge=1`: also volumes) |
//! | GET    | /v1/sessions/{id}/exec        | WebSocket, see [`exec`]    |
//! | GET    | /v1/sessions/{id}/agent       | WebSocket, see [`agent`]   |
//! | GET    | /v1/sessions/{id}/log         | → `Vec<serde_json::Value>` (`?tail=N`) |
//! | POST   | /v1/sessions/{id}/attachments | tar archive → `Vec<`[`attach::Attachment`]`>` |
//! | GET    | /v1/auth                      | → `Vec<`[`AgentAuthStatus`]`>` |
//! | PUT    | /v1/auth/{agent}              | [`AuthUpdate`] → [`AgentAuthStatus`] |
//! | GET    | /v1/github/{owner}/{repo}     | → [`GithubStatus`] |
//! | PUT    | /v1/github/{owner}/{repo}     | [`GithubUpdate`] → [`GithubStatus`] |
//! | GET    | /v1/agents                    | → `Vec<`[`AgentInfo`]`>` (`?latest=1` asks npm) |
//! | POST   | /v1/agents/{name}/update      | [`AgentUpdate`] → [`AgentUpdated`] (builds; minutes) |
//! | GET    | /v1/sessions/{id}/previews    | → `Vec<`[`Preview`]`>`     |
//! | POST   | /v1/sessions/{id}/previews/{port} | [`PreviewSettings`] → [`Preview`] |
//! | GET    | /v1/files                     | → [`files::FilesReport`]   |
//! | PUT    | /v1/files                     | [`files::FilesUpdate`] → [`files::FilesReport`] |
//! | POST   | /v1/files/check               | [`files::FilesUpdate`] → [`files::FilesReport`], saves nothing |
//!
//! Previews themselves are served on 127.0.0.1 ([`Version::preview_port`], 7770
//! by default) at `http://<session>-<port>.localhost:<preview port>/`.
//!
//! Errors are a non-2xx status with an [`ErrorBody`].

pub mod attach;
pub mod files;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use fortling_driver::TermSize;
pub use fortling_policy::{Change, Direction};

pub const API_VERSION: &str = "v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Version {
    pub version: String,
    pub api: String,
    pub drivers: Vec<String>,
    /// Port of the preview server on 127.0.0.1, if it is running.
    #[serde(default)]
    pub preview_port: Option<u16>,
    /// The daemon's process, to tell a restarted daemon from the old one.
    #[serde(default)]
    pub pid: u32,
}

/// An agent CLI fortling can install (`GET /v1/agents`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    /// `agent.name`, e.g. `claude-code`.
    pub name: String,
    /// npm package.
    pub package: String,
    /// The version unpinned repos use (installed last).
    pub current: Option<String>,
    /// Newest on npm (`?latest=1` only).
    pub latest: Option<String>,
}

/// Body of `POST /v1/agents/{name}/update`. No version: the latest.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentUpdate {
    pub version: Option<String>,
}

/// Reply of `POST /v1/agents/{name}/update`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentUpdated {
    pub agent: AgentInfo,
    /// What was installed, e.g. "installed claude-code 2.1.9 on base/node-24".
    pub actions: Vec<String>,
}

/// One way to sign an agent in (`GET /v1/auth`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthCredential {
    /// e.g. `subscription`, `api-key`.
    pub id: String,
    pub label: String,
    /// The variable the agent reads; it holds a placeholder in the sandbox.
    pub env: String,
    /// How to obtain the value.
    pub how: String,
    /// A value is stored in the keychain.
    pub stored: bool,
    /// The only hosts this credential is sent to (once approved).
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// An agent's sign-in (`GET /v1/auth`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAuthStatus {
    /// `agent.name`.
    pub agent: String,
    pub label: String,
    pub credentials: Vec<AuthCredential>,
    /// The credential in use; `None`: not connected.
    pub selected: Option<String>,
    /// Hosts the selected (else the first) credential is sent to, and only these.
    pub hosts: Vec<String>,
    /// Hosts an agent catalog update adds for the selected credential; they
    /// are not used until approved at `fortling up` (or by connecting again).
    #[serde(default)]
    pub pending_hosts: Vec<String>,
}

/// Body of `PUT /v1/auth/{agent}`. `credential: None` disconnects (the stored
/// value stays in the keychain). `value`, if given, is stored first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthUpdate {
    pub credential: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
}

/// The user's GitHub connection for one repository
/// (`GET /v1/github/{owner}/{repo}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GithubStatus {
    pub repository: String,
    pub connected: bool,
    /// A token is in the keychain (it stays there after disconnecting).
    pub stored: bool,
}

/// Body of `PUT /v1/github/{owner}/{repo}`. `value`, if given when connecting,
/// is stored first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GithubUpdate {
    pub connected: bool,
    #[serde(default)]
    pub value: Option<String>,
}

/// Reply of `POST /v1/sessions/{id}/down?purge=1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownResponse {
    pub removed_volumes: Vec<String>,
}

/// A dev server in a sandbox, reachable at `url` (see `GET .../previews`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub port: u16,
    /// `http://<session>-<port>.localhost:<preview port>/`
    pub url: String,
    /// Requests reach the server with `Host: localhost:<port>` (and matching
    /// `Origin`/`Referer`); redirects to `localhost:<port>` map back to `url`.
    pub rewrite_host: bool,
    /// Bound to the sandbox's loopback only (still previewable).
    pub loopback_only: bool,
    /// Goes up when the page may be stale: page source files in the workspace
    /// changed, or the server came back. Only comparable with earlier values.
    #[serde(default)]
    pub revision: u64,
    /// A WebSocket to it is open, so it is taken to reload itself (HMR).
    #[serde(default)]
    pub live_reload: bool,
}

/// Body of `POST /v1/sessions/{id}/previews/{port}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewSettings {
    pub rewrite_host: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpRequest {
    /// Absolute path of the agent.yaml to bring up.
    pub spec_path: PathBuf,
    pub profile: Option<String>,
    /// Digest from a previous [`NeedsApproval`], confirming a person approved
    /// exactly those changes. Ignored if the spec has changed since.
    pub approve: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpResponse {
    pub session: SessionStatus,
    /// What the reconcile did, e.g. "created", "updated resources", "no changes".
    pub actions: Vec<String>,
    pub warnings: Vec<String>,
}

/// Returned with 409 when applying the spec would widen what the sandbox may do.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NeedsApproval {
    pub session: String,
    /// All changes against what is applied (or the baseline, for a new session).
    pub changes: Vec<Change>,
    /// Pass back as [`UpRequest::approve`].
    pub digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Sandbox running and matching the applied spec.
    Running,
    /// Stopped on request.
    Stopped,
    /// Stopped because `runtime.resources.timeout` elapsed.
    Expired,
    /// The runtime has no sandbox for this session.
    Missing,
    /// Present but not in a state we expect.
    Unknown,
}

/// Where the agent CLI in a sandbox comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentCli {
    /// fortling installed it as an image layer, and can update it.
    Installed,
    /// The image brings its own; updating it means changing the image.
    Image,
    /// `agent.command` is not in the image: the agent cannot start.
    Missing,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatus {
    pub id: String,
    pub spec_path: PathBuf,
    /// The host folder mounted at `/workspace`.
    #[serde(default)]
    pub workspace: Option<PathBuf>,
    pub profile: Option<String>,
    pub driver: String,
    pub phase: Phase,
    /// Runtime id of the sandbox (changes when it is recreated).
    pub sandbox_id: Option<String>,
    pub image: String,
    /// `agent.name` and the version of its CLI, if known.
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub agent_version: Option<String>,
    /// Where that CLI comes from. `None` if not known (a custom agent, or a
    /// session started by an older fortling).
    #[serde(default)]
    pub agent_cli: Option<AgentCli>,
    /// agent.yaml pins `agent.version` (updates do not apply to this repo).
    #[serde(default)]
    pub agent_pinned: bool,
    pub isolation: String,
    pub cpus: f64,
    pub memory_bytes: u64,
    pub timeout_secs: u64,
    /// Unix seconds.
    pub started_at: Option<u64>,
    /// Unix seconds.
    pub expires_at: Option<u64>,
    /// Edits to agent.yaml the daemon has not applied.
    pub pending: Option<Pending>,
    pub last_error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub reason: PendingReason,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PendingReason {
    /// Widens access; run `fortling up` to review and approve.
    NeedsApproval,
    /// Needs the sandbox recreated; run `fortling up` to apply.
    NeedsRestart,
    /// agent.yaml no longer validates; see `last_error`.
    Invalid,
}

/// Session id for an agent.yaml: readable prefix plus a hash of its canonical
/// path, so two repos with the same name do not collide.
pub fn session_id(spec_path: &Path) -> String {
    let dir = spec_path.parent().unwrap_or(spec_path);
    let base: String = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let base = base.trim_matches('-');
    let base = if base.is_empty() {
        "repo"
    } else {
        &base[..base.len().min(24)]
    };
    let hash = Sha256::digest(spec_path.to_string_lossy().as_bytes());
    let hex: String = hash.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("fortling-{}-{hex}", base.trim_end_matches('-'))
}

/// The exec WebSocket protocol.
///
/// 1. Client sends one text frame: [`exec::Start`].
/// 2. Then, client → server: binary frames are stdin; text frames are
///    [`exec::ClientMsg`] (resize, eof).
/// 3. Server → client: binary frames whose first byte is the stream
///    ([`exec::STDOUT`] or [`exec::STDERR`]) followed by data; finally one text
///    frame [`exec::ServerMsg::Exit`] (or `Error`), then close.
pub mod exec {
    use super::*;

    pub const STDOUT: u8 = 1;
    pub const STDERR: u8 = 2;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Start {
        pub cmd: Vec<String>,
        pub tty: bool,
        pub stdin: bool,
        pub size: Option<TermSize>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ClientMsg {
        Resize(TermSize),
        Eof,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ServerMsg {
        Exit(Option<i64>),
        Error(String),
    }
}

/// The agent terminal WebSocket protocol.
///
/// The daemon runs the spec's `agent.command` in a PTY inside the sandbox and
/// keeps it running between attachments: closing a window does not stop the
/// agent. It starts on the first attach (and again on [`agent::ClientMsg::Restart`]
/// after it exits). Several clients may attach at once; they share the terminal.
///
/// 1. Client sends one text frame: [`agent::Attach`].
/// 2. Server sends [`agent::ServerMsg::Attached`], then one binary frame with the
///    recent output (the scrollback, possibly empty), then live output as binary
///    frames. Text frames carry [`agent::ServerMsg`] events.
/// 3. Client → server: binary frames are keyboard input; text frames are
///    [`agent::ClientMsg`].
///
/// A client that falls too far behind is sent [`agent::ServerMsg::Error`] and
/// closed; reattaching replays the scrollback.
pub mod agent {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Attach {
        pub size: Option<TermSize>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ClientMsg {
        Resize(TermSize),
        /// Start the agent again after it exited. Ignored while it runs.
        Restart,
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ServerMsg {
        Attached(AgentState),
        /// The agent was (re)started.
        Started(AgentState),
        /// The agent process ended.
        Exited {
            code: Option<i64>,
        },
        Error(String),
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct AgentState {
        pub command: Vec<String>,
        pub running: bool,
        /// Exit code of the last run, when it is not running.
        pub exit_code: Option<i64>,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_stable_readable_and_distinct() {
        let a = session_id(Path::new("/home/u/src/My App/agent.yaml"));
        assert!(a.starts_with("fortling-my-app-"), "{a}");
        assert_eq!(a, session_id(Path::new("/home/u/src/My App/agent.yaml")));
        assert_ne!(a, session_id(Path::new("/home/v/src/My App/agent.yaml")));
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        let long = session_id(Path::new(
            "/x/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/agent.yaml",
        ));
        assert!(long.len() < 50);
        assert!(session_id(Path::new("/agent.yaml")).starts_with("fortling-repo-"));
    }

    #[test]
    fn exec_messages_are_tagged() {
        let m = serde_json::to_string(&exec::ClientMsg::Resize(TermSize { cols: 80, rows: 24 }))
            .unwrap();
        assert_eq!(m, r#"{"resize":{"cols":80,"rows":24}}"#);
        assert_eq!(
            serde_json::to_string(&exec::ClientMsg::Eof).unwrap(),
            r#""eof""#
        );
        assert_eq!(
            serde_json::to_string(&exec::ServerMsg::Exit(Some(3))).unwrap(),
            r#"{"exit":3}"#
        );
    }

    #[test]
    fn agent_messages_are_tagged() {
        assert_eq!(
            serde_json::to_string(&agent::ClientMsg::Restart).unwrap(),
            r#""restart""#
        );
        assert_eq!(
            serde_json::to_string(&agent::ServerMsg::Exited { code: Some(0) }).unwrap(),
            r#"{"exited":{"code":0}}"#
        );
        let a: agent::Attach = serde_json::from_str(r#"{"size":{"cols":100,"rows":30}}"#).unwrap();
        assert_eq!(
            a.size,
            Some(TermSize {
                cols: 100,
                rows: 30
            })
        );
    }
}
