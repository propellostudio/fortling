// The only module that talks to the host. Inside Tauri it uses IPC; the same UI
// will later run as a web console against the daemon's HTTP API, so keep every
// host call behind this interface.
import type { PresetChoice } from "./access";
import type { InitChoices } from "./initDraft";
import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open as openDialog } from "@tauri-apps/plugin-dialog";

export type Layer =
  | { kind: "preset"; name: string }
  | { kind: "file" }
  | { kind: "profile"; name: string }
  | { kind: "user" }
  | { kind: "builtin" };

export interface FieldOrigin {
  layer: Layer;
  op?: "replace" | "append";
  history?: [Layer, "replace" | "append"][];
}

export type SharedKind = "instructions" | "reference";

/** One of the user's files or folders shared with the agent. */
export interface SharedFile {
  path: string;
  kind: SharedKind;
  /** Files that look secret but are shared anyway. */
  include?: string[];
}

export interface FileReport {
  path: string;
  bytes: number;
  /** Why it looks secret, if it does. */
  flagged: string | null;
  shared: boolean;
}

export interface EntryReport extends SharedFile {
  error: string | null;
  files: FileReport[];
  notes: string[];
}

export interface FilesReport {
  entries: EntryReport[];
}

export interface ResolvedView {
  preset: string;
  profile: string | null;
  value: Record<string, unknown>;
  origins: Record<string, FieldOrigin>;
  warnings: string[];
}

/** M7: what the settings form is built from. */
export interface SettingsView {
  schema: Record<string, unknown>;
  text: string;
  file: Record<string, unknown> | null;
  problem: string | null;
  resolved: ResolvedView | null;
}

/** One field of agent.yaml to set, or to remove (`value` undefined/null → follow the preset). */
export interface FieldChange {
  path: string[];
  value?: unknown;
}

export interface Change {
  field: string;
  summary: string;
  direction: "widen" | "tighten" | "neutral";
}

export interface SessionStatus {
  id: string;
  spec_path: string;
  profile: string | null;
  phase: "running" | "stopped" | "expired" | "missing" | "unknown";
  image: string;
  agent: string;
  agent_version: string | null;
  /** Where the agent's CLI comes from; null or absent if not known. */
  agent_cli?: "installed" | "image" | "missing" | null;
  agent_pinned: boolean;
  isolation: string;
  timeout_secs: number;
  warnings: string[];
  last_error: string | null;
  /** An agent.yaml edit not applied yet. Absent when there is none. */
  pending?: { reason: "needs-approval" | "needs-restart" | "invalid"; changes: Change[] } | null;
}

export type OpenResult =
  | { kind: "ready"; session: SessionStatus; actions: string[]; warnings: string[] }
  | { kind: "needsApproval"; changes: Change[]; digest: string }
  /** No agent.yaml in the folder (deleted since it was opened). */
  | { kind: "noSpec" };

export interface AgentState {
  command: string[];
  running: boolean;
  exit_code: number | null;
}

/** Agent terminal events, in order. `output` data is base64. */
export type TermEvent =
  | { type: "attached"; state: AgentState }
  | { type: "output"; data: string }
  | { type: "started"; state: AgentState }
  | { type: "exited"; code: number | null }
  | { type: "error"; message: string }
  | { type: "closed" };

export interface AgentInfo {
  name: string;
  package: string;
  current: string | null;
  latest: string | null;
}

export interface AuthCredential {
  id: string;
  label: string;
  env: string;
  how: string;
  stored: boolean;
  /** The only hosts this credential is sent to (once approved). */
  hosts: string[];
}

/** An agent's sign-in (daemon API shape). */
export interface AgentAuthStatus {
  agent: string;
  label: string;
  credentials: AuthCredential[];
  selected: string | null;
  hosts: string[];
  /** Hosts an agent catalog update adds for the selected credential, awaiting approval at Start. */
  pending_hosts: string[];
}

/** A dev server in the sandbox (daemon API shape). */
export interface Preview {
  port: number;
  url: string;
  rewrite_host: boolean;
  /** Goes up when the page may be stale. */
  revision: number;
  /** The page holds a WebSocket open, so it reloads itself. */
  live_reload: boolean;
  loopback_only: boolean;
}

export interface PreviewList {
  previewPort: number;
  previews: Preview[];
}

/** One session log entry (daemon `GET /v1/sessions/{id}/log`); fields depend on `kind`. */
export interface LogEntry {
  ts: number;
  /** egress, fortling, sandbox (reported from inside the sandbox), workspace */
  source: string;
  /** dns, tls, http, warning, command, file */
  kind: string;
  [field: string]: unknown;
}

/** Activity filters: the daemon's log categories. */
export type LogCategory = "command" | "file" | "network" | "secret" | "blocked" | "warning";

export interface DiffLine {
  /** " " kept, "-" removed, "+" added */
  op: string;
  text: string;
}

export interface AllowPreview {
  host: string;
  /** agent.yaml as it was shown; passed back on save. */
  before: string;
  diff: DiffLine[];
}

/** CSS pixels in the window's UI webview. */
export interface Bounds {
  x: number;
  y: number;
  width: number;
  height: number;
  /** `window.innerHeight`: where the page starts in the window (title bar). */
  viewportHeight: number;
}

/** A folder, canonical, and whether it has an agent.yaml. */
export interface RepoCheck {
  dir: string;
  hasSpec: boolean;
}

/** The user's GitHub connection for one repository (daemon API shape). */
export interface GithubStatus {
  repository: string;
  connected: boolean;
  /** A token is in the keychain. */
  stored: boolean;
}

/** The starter agent.yaml for a repo without one, for review. */
export interface InitPreview {
  /** Send back to change a choice or save. */
  choices: InitChoices;
  /** What the file in `text` says, Customize's edits included. */
  agent: string;
  preset: string;
  image: string;
  allow: string[];
  agents: { name: string; label: string }[];
  presets: PresetChoice[];
  /** Catalog images; `marker`: the file in the repo that suggests it. */
  images: { image: string; label: string; marker: string | null }[];
  /** Stacks and frameworks found in the repo. */
  detected: string[];
  /** `owner/name` of a github.com `origin` remote, to offer GitHub access. */
  repository: string | null;
  /** Whether this host can have gVisor (macOS cannot). */
  gvisor: boolean;
  text: string;
  /** The starter resolved (preset and sign-in included), for the summary. */
  resolved: ResolvedView;
}

export interface RecentProject {
  repo: string;
  profile: string | null;
}

/** Recently opened projects, newest first. */
export interface Projects {
  recent: RecentProject[];
}

/** App menu items the UI acts on. */
export type MenuAction = "open-project" | "close-project";

export interface DaemonStatus {
  daemon: string;
  app: string;
}

/** A file copied into the sandbox. */
export interface Attachment {
  name: string;
  /** Absolute path in the sandbox, safe to paste into a terminal. */
  path: string;
  bytes: number;
}

/** `typed`: the sandbox paths, escaped for a terminal. `notes`: what was left out of folders. `folder`: one was copied. */
export type AttachResult =
  | { kind: "attached"; typed: string; notes: string[]; folder: boolean }
  | { kind: "mayHoldCredentials"; names: string[] };

/** `files`: copied files, for `attachPaths`. `image`: it is in the sandbox. */
export type Pasted =
  | { kind: "files"; paths: string[] }
  | { kind: "image"; attachment: Attachment }
  | { kind: "neither" };

export interface Backend {
  repoCheck(repo: string): Promise<RepoCheck>;
  /** The agent.yaml `fortling init` would write; choices left out are detected. Nothing is written. */
  initPreview(repo: string, choices: Partial<InitChoices>): Promise<InitPreview>;
  /** Write that agent.yaml, if it is still what `text` shows and none exists yet. */
  initSave(repo: string, choices: InitChoices, text: string): Promise<void>;
  projects(): Promise<Projects>;
  /** The project this window had open when the app last ran. */
  projectRestore(): Promise<RecentProject | null>;
  /** This window is about to show `repo` (null: nothing). False if another window shows it: that one comes to the front. */
  projectShow(repo: string | null): Promise<boolean>;
  /** A project opened in this window with a valid agent.yaml: newest recent, reopened at launch. */
  projectOpened(repo: string, profile: string | null): Promise<void>;
  /** This window's project was closed: don't reopen it at launch; `forget` drops it from the recent list. */
  projectClosed(forget: string | null): Promise<void>;
  /** Every session the daemon knows. */
  sessionsList(): Promise<SessionStatus[]>;
  /** Stop a session's sandbox; Start runs it again. */
  sessionStop(session: string): Promise<SessionStatus>;
  /** Calls `f` for each app menu action meant for this window; returns an unsubscribe function. */
  onMenu(f: (action: MenuAction) => void): Promise<() => void>;
  /** Calls `f` with the paths of anything dropped on the window. */
  onDrop(f: (paths: string[]) => void): Promise<() => void>;
  resolveSpec(repo: string, profile: string | null): Promise<ResolvedView>;
  /** Native folder picker; null if cancelled. */
  pickRepo(): Promise<string | null>;
  /** `fortling up` for a repo. Pass `approve` (a digest) after the person accepts widening changes. */
  openRepo(repo: string, profile: string | null, approve: string | null): Promise<OpenResult>;
  /** The session log, newest last (at most `tail` entries). */
  sessionLog(session: string, tail: number, category: LogCategory | null): Promise<LogEntry[]>;
  /** The agent.yaml change that would allow `host`; nothing is written. */
  allowHostPreview(repo: string, profile: string | null, host: string): Promise<AllowPreview>;
  /** Write that change, if agent.yaml still reads `before`. */
  allowHostSave(repo: string, profile: string | null, host: string, before: string): Promise<void>;
  settingsLoad(repo: string, profile: string | null): Promise<SettingsView>;
  /** The same for a new agent.yaml that is not written yet. */
  settingsDraft(text: string, profile: string | null): Promise<SettingsView>;
  settingsPreview(before: string, changes: FieldChange[]): Promise<{ diff: DiffLine[] }>;
  settingsSave(repo: string, before: string, changes: FieldChange[]): Promise<void>;
  terminalAttach(session: string, cols: number, rows: number, onEvent: (e: TermEvent) => void): Promise<number>;
  terminalInput(handle: number, data: Uint8Array): Promise<void>;
  terminalResize(handle: number, cols: number, rows: number): Promise<void>;
  terminalRestart(handle: number): Promise<void>;
  /** Files on the clipboard, or its image, copied into the sandbox (not looked for if there is text). Only call this when the person pastes. */
  pasteClipboard(session: string, hasText: boolean): Promise<Pasted>;
  /** Native file picker for attachments; empty if cancelled. */
  pickFiles(): Promise<string[]>;
  /** Give the agent files and folders the person dropped, pasted or chose; copies those outside the workspace. */
  attachPaths(session: string, paths: string[], allowCredentials: boolean): Promise<AttachResult>;
  /** Stop showing the terminal; the agent keeps running. */
  terminalDetach(handle: number): Promise<void>;
  /** The running daemon's version and the app's; asking starts the daemon if needed. */
  daemonStatus(): Promise<DaemonStatus>;
  /** Replace the running daemon with the installed one. Ends running agents' terminals. */
  daemonRestart(): Promise<DaemonStatus>;
  /** Agent CLIs; `latest` asks npm. */
  agentsList(latest: boolean): Promise<AgentInfo[]>;
  /** Install the latest version of an agent CLI; returns the version. */
  agentUpdate(name: string): Promise<string | null>;
  /** Each built-in agent's sign-in. */
  authList(): Promise<AgentAuthStatus[]>;
  /** Store `value` (if given) in the keychain and use `credential` for `agent`. */
  authConnect(agent: string, credential: string, value: string | null): Promise<AgentAuthStatus>;
  filesList(): Promise<FilesReport>;
  /** What a changed list would share; saves nothing. */
  filesCheck(files: SharedFile[]): Promise<FilesReport>;
  filesSave(files: SharedFile[]): Promise<FilesReport>;
  /** Choose files, or a folder, to share. */
  pickShared(folder: boolean): Promise<string[]>;
  /** `owner/name` of the project's github.com `origin` remote, if it has one. */
  githubOrigin(repo: string): Promise<string | null>;
  /** Open GitHub's token page in the system browser, filled in for `repository`. */
  githubOpenTokenPage(repository: string): Promise<void>;
  githubStatus(repository: string): Promise<GithubStatus>;
  /** Store `value` (if given) and connect `repository`, or disconnect it. */
  githubConnect(repository: string, connected: boolean, value: string | null): Promise<GithubStatus>;
  previewList(session: string): Promise<PreviewList>;
  previewSetRewrite(session: string, port: number, rewriteHost: boolean): Promise<Preview>;
  /** Show a preview URL in the isolated preview webview, placed at `bounds`. */
  previewShow(url: string, bounds: Bounds): Promise<void>;
  previewBounds(bounds: Bounds): Promise<void>;
  previewHide(): Promise<void>;
  previewReload(): Promise<void>;
  previewOpenExternal(url: string): Promise<void>;
}

const tauriBackend: Backend = {
  daemonStatus: () => invoke<DaemonStatus>("daemon_status"),
  daemonRestart: () => invoke<DaemonStatus>("daemon_restart"),
  repoCheck: (repo) => invoke<RepoCheck>("repo_check", { repo }),
  initPreview: (repo, choices) => invoke<InitPreview>("init_preview", { repo, choices }),
  initSave: (repo, choices, text) => invoke("init_save", { repo, choices, text }),
  projects: () => invoke<Projects>("projects_get"),
  projectRestore: () => invoke<RecentProject | null>("project_restore"),
  projectShow: (repo) => invoke<boolean>("project_show", { repo }),
  projectOpened: (repo, profile) => invoke("project_opened", { repo, profile }),
  projectClosed: (forget) => invoke("project_closed", { forget }),
  sessionsList: () => invoke<SessionStatus[]>("sessions_list"),
  sessionStop: (session) => invoke<SessionStatus>("session_stop", { session }),
  // Not the global listen(): that also hears events sent to other windows.
  onMenu: (f) => getCurrentWebview().listen<MenuAction>("menu", (e) => f(e.payload)),
  onDrop: (f) =>
    getCurrentWebview().onDragDropEvent((e) => {
      if (e.payload.type === "drop" && e.payload.paths.length > 0) f(e.payload.paths);
    }),
  resolveSpec: (repo, profile) => invoke<ResolvedView>("resolve_spec", { repo, profile }),
  pickRepo: async () => {
    const picked = await openDialog({ directory: true, multiple: false, title: "Choose a repository" });
    return typeof picked === "string" ? picked : null;
  },
  openRepo: (repo, profile, approve) => invoke<OpenResult>("open_repo", { repo, profile, approve }),
  sessionLog: (session, tail, category) => invoke<LogEntry[]>("session_log", { session, tail, category }),
  allowHostPreview: (repo, profile, host) => invoke<AllowPreview>("allow_host_preview", { repo, profile, host }),
  allowHostSave: (repo, profile, host, before) => invoke("allow_host_save", { repo, profile, host, before }),
  settingsLoad: (repo, profile) => invoke<SettingsView>("settings_load", { repo, profile }),
  settingsDraft: (text, profile) => invoke<SettingsView>("settings_draft", { text, profile }),
  settingsPreview: (before, changes) => invoke<{ diff: DiffLine[] }>("settings_preview", { before, changes }),
  settingsSave: (repo, before, changes) => invoke("settings_save", { repo, before, changes }),
  terminalAttach: (session, cols, rows, onEvent) => {
    const onEventChannel = new Channel<TermEvent>();
    onEventChannel.onmessage = onEvent;
    return invoke<number>("terminal_attach", { session, cols, rows, onEvent: onEventChannel });
  },
  terminalInput: (handle, data) => invoke("terminal_input", { handle, data: Array.from(data) }),
  terminalResize: (handle, cols, rows) => invoke("terminal_resize", { handle, cols, rows }),
  terminalRestart: (handle) => invoke("terminal_restart", { handle }),
  terminalDetach: (handle) => invoke("terminal_detach", { handle }),
  pasteClipboard: (session, hasText) => invoke<Pasted>("paste_clipboard", { session, hasText }),
  pickFiles: async () => (await openDialog({ multiple: true, title: "Attach files" })) ?? [],
  attachPaths: (session, paths, allowCredentials) =>
    invoke<AttachResult>("attach_paths", { session, paths, allowCredentials }),
  agentsList: (latest) => invoke<AgentInfo[]>("agents_list", { latest }),
  agentUpdate: async (name) =>
    (await invoke<{ agent: AgentInfo }>("agent_update", { name })).agent.current,
  authList: () => invoke<AgentAuthStatus[]>("auth_list"),
  authConnect: (agent, credential, value) =>
    invoke<AgentAuthStatus>("auth_connect", { agent, credential, value }),
  filesList: () => invoke<FilesReport>("files_list"),
  filesCheck: (files) => invoke<FilesReport>("files_check", { files }),
  filesSave: (files) => invoke<FilesReport>("files_save", { files }),
  pickShared: async (folder) => {
    const picked = await openDialog({ directory: folder, multiple: true, title: "Share with the agent" });
    return picked === null ? [] : [picked].flat();
  },
  githubOrigin: (repo) => invoke<string | null>("github_origin", { repo }),
  githubOpenTokenPage: (repository) => invoke("github_open_token_page", { repository }),
  githubStatus: (repository) => invoke<GithubStatus>("github_status", { repository }),
  githubConnect: (repository, connected, value) =>
    invoke<GithubStatus>("github_connect", { repository, connected, value }),
  previewList: (session) => invoke<PreviewList>("preview_list", { session }),
  previewSetRewrite: (session, port, rewriteHost) =>
    invoke<Preview>("preview_set_rewrite", { session, port, rewriteHost }),
  previewShow: (url, bounds) => invoke("preview_show", { url, bounds }),
  previewBounds: (bounds) => invoke("preview_bounds", { bounds }),
  previewHide: () => invoke("preview_hide"),
  previewReload: () => invoke("preview_reload"),
  previewOpenExternal: (url) => invoke("preview_open_external", { url }),
};

const noBackend = () => Promise.reject(new Error("No backend: run inside the desktop app."));
const unavailable: Backend = {
  daemonStatus: noBackend,
  daemonRestart: noBackend,
  repoCheck: noBackend,
  initPreview: noBackend,
  initSave: noBackend,
  projects: async () => ({ recent: [] }),
  projectRestore: async () => null,
  projectShow: async () => true,
  projectOpened: async () => {},
  projectClosed: async () => {},
  sessionsList: noBackend,
  sessionStop: noBackend,
  onMenu: async () => () => {},
  onDrop: async () => () => {},
  resolveSpec: noBackend,
  pickRepo: noBackend,
  openRepo: noBackend,
  sessionLog: noBackend,
  allowHostPreview: noBackend,
  allowHostSave: noBackend,
  settingsLoad: noBackend,
  settingsDraft: noBackend,
  settingsPreview: noBackend,
  settingsSave: noBackend,
  terminalAttach: noBackend,
  terminalInput: noBackend,
  terminalResize: noBackend,
  terminalRestart: noBackend,
  terminalDetach: noBackend,
  pasteClipboard: noBackend,
  pickFiles: noBackend,
  attachPaths: noBackend,
  agentsList: noBackend,
  agentUpdate: noBackend,
  authList: noBackend,
  authConnect: noBackend,
  filesList: noBackend,
  filesCheck: noBackend,
  filesSave: noBackend,
  pickShared: noBackend,
  githubOrigin: noBackend,
  githubOpenTokenPage: noBackend,
  githubStatus: noBackend,
  githubConnect: noBackend,
  previewList: noBackend,
  previewSetRewrite: noBackend,
  previewShow: noBackend,
  previewBounds: noBackend,
  previewHide: noBackend,
  previewReload: noBackend,
  previewOpenExternal: noBackend,
};

export const backend: Backend = isTauri() ? tauriBackend : unavailable;

export function layerLabel(l: Layer): string {
  return "name" in l ? `${l.kind}:${l.name}` : l.kind;
}
