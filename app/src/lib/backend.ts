// The only module that talks to the host. Inside Tauri it uses IPC; the same UI
// will later run as a web console against the daemon's HTTP API, so keep every
// host call behind this interface.
import { invoke, isTauri } from "@tauri-apps/api/core";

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

export interface Backend {
  resolveSpec(repo: string, profile: string | null): Promise<ResolvedView>;
}

const tauriBackend: Backend = {
  resolveSpec: (repo, profile) => invoke<ResolvedView>("resolve_spec", { repo, profile }),
};

const unavailable: Backend = {
  resolveSpec: () => Promise.reject(new Error("No backend: run inside the desktop app.")),
};

export const backend: Backend = isTauri() ? tauriBackend : unavailable;

export function layerLabel(l: Layer): string {
  return "name" in l ? `${l.kind}:${l.name}` : l.kind;
}
