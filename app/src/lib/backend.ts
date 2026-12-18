// The only module that talks to the host. Inside Tauri it uses IPC; the same UI
// will later run as a web console against the daemon's HTTP API, so keep every
// host call behind this interface.
import { Channel, invoke, isTauri } from "@tauri-apps/api/core";
import { open as openDialog } from "@tauri-apps/plugin-dialog";

export type Layer =
  | { kind: "preset"; name: string }
  | { kind: "file" }
  | { kind: "profile"; name: string }
  | { kind: "builtin" };

export interface FieldOrigin {
  layer: Layer;
  op?: "replace" | "append";
  history?: [Layer, "replace" | "append"][];
}

export interface ResolvedView {
  preset: string;
  profile: string | null;
  value: Record<string, unknown>;
  origins: Record<string, FieldOrigin>;
  warnings: string[];
}

export interface Change {
  field: string;
  summary: string;
  direction: "widen" | "tighten" | "neutral";
}

export interface SessionStatus {
  id: string;
  phase: "running" | "stopped" | "expired" | "missing" | "unknown";
  image: string;
  isolation: string;
  warnings: string[];
  last_error: string | null;
}

export type OpenResult =
  | { kind: "ready"; session: SessionStatus; actions: string[]; warnings: string[] }
  | { kind: "needsApproval"; changes: Change[]; digest: string };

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

export interface Backend {
  resolveSpec(repo: string, profile: string | null): Promise<ResolvedView>;
  /** Native folder picker; null if cancelled. */
  pickRepo(): Promise<string | null>;
  /** `agentd up` for a repo. Pass `approve` (a digest) after the person accepts widening changes. */
  openRepo(repo: string, profile: string | null, approve: string | null): Promise<OpenResult>;
  terminalAttach(session: string, cols: number, rows: number, onEvent: (e: TermEvent) => void): Promise<number>;
  terminalInput(handle: number, data: Uint8Array): Promise<void>;
  terminalResize(handle: number, cols: number, rows: number): Promise<void>;
  terminalRestart(handle: number): Promise<void>;
  /** Stop showing the terminal; the agent keeps running. */
  terminalDetach(handle: number): Promise<void>;
}

const tauriBackend: Backend = {
  resolveSpec: (repo, profile) => invoke<ResolvedView>("resolve_spec", { repo, profile }),
  pickRepo: async () => {
    const picked = await openDialog({ directory: true, multiple: false, title: "Choose a repository" });
    return typeof picked === "string" ? picked : null;
  },
  openRepo: (repo, profile, approve) => invoke<OpenResult>("open_repo", { repo, profile, approve }),
  terminalAttach: (session, cols, rows, onEvent) => {
    const onEventChannel = new Channel<TermEvent>();
    onEventChannel.onmessage = onEvent;
    return invoke<number>("terminal_attach", { session, cols, rows, onEvent: onEventChannel });
  },
  terminalInput: (handle, data) => invoke("terminal_input", { handle, data: Array.from(data) }),
  terminalResize: (handle, cols, rows) => invoke("terminal_resize", { handle, cols, rows }),
  terminalRestart: (handle) => invoke("terminal_restart", { handle }),
  terminalDetach: (handle) => invoke("terminal_detach", { handle }),
};

const noBackend = () => Promise.reject(new Error("No backend: run inside the desktop app."));
const unavailable: Backend = {
  resolveSpec: noBackend,
  pickRepo: noBackend,
  openRepo: noBackend,
  terminalAttach: noBackend,
  terminalInput: noBackend,
  terminalResize: noBackend,
  terminalRestart: noBackend,
  terminalDetach: noBackend,
};

export const backend: Backend = isTauri() ? tauriBackend : unavailable;

export function layerLabel(l: Layer): string {
  return "name" in l ? `${l.kind}:${l.name}` : l.kind;
}
