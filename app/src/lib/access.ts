// A resolved agent.yaml in plain words: what the sandbox gets. Shown when a
// new agent.yaml is reviewed and in the Access tab. Pure, so it is unit-tested
// (tests/access.test.ts).

export interface AccessSummary {
  files: string;
  readonlyPaths: string[];
  network: string;
  hosts: string[];
  localNetwork: boolean;
  secrets: { name: string; hosts: string[] }[];
  machine: string;
  previews: string;
}

type Obj = Record<string, unknown>;
const obj = (v: unknown): Obj => (v && typeof v === "object" && !Array.isArray(v) ? (v as Obj) : {});
const strs = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : []);

/** "4Gi" → "4 GB", "512Mi" → "512 MB". */
export function memory(v: unknown): string {
  if (typeof v !== "string") return "";
  const m = /^(\d+(?:\.\d+)?)\s*(Gi|G|Mi|M)$/.exec(v.trim());
  if (!m) return v;
  return `${m[1]} ${m[2].startsWith("G") ? "GB" : "MB"}`;
}

/** "4h" → "4 hours", "30m" → "30 minutes", "1h30m" stays as written. */
export function duration(v: unknown): string {
  if (typeof v !== "string") return "";
  const m = /^(\d+)(h|m)$/.exec(v.trim());
  if (!m) return v;
  const n = Number(m[1]);
  const unit = m[2] === "h" ? "hour" : "minute";
  return `${n} ${unit}${n === 1 ? "" : "s"}`;
}

/** A preset, by what it decides. */
export interface PresetChoice {
  name: string;
  /** Every internet host is reachable, not only the allowed ones. */
  open: boolean;
  isolation: string;
  timeout: string;
}

/** A preset in one line. `gvisor`: this host can have gVisor (macOS cannot). */
export function presetLine(p: PresetChoice, gvisor: boolean): string {
  const network = p.open ? "Reaches any internet host" : "Reaches only the hosts you allow";
  const isolation =
    p.isolation !== "gvisor" ? "Docker container" : gvisor ? "gVisor sandbox" : "Docker container, as macOS has no gVisor";
  return `${network}. ${isolation}. Stops after ${duration(p.timeout)}.`;
}

export function summarize(value: Obj): AccessSummary {
  const runtime = obj(value.runtime);
  const res = obj(runtime.resources);
  const ws = obj(value.workspace);
  const egress = obj(obj(value.network).egress);
  const secrets = Object.entries(obj(value.secrets)).map(([name, s]) => ({ name, hosts: strs(obj(s).hosts) }));
  const preview = obj(value.preview);

  const readonlyPaths = [...strs(ws.protected), ...strs(ws.readonly)];
  const files =
    "This folder, read-write." +
    (readonlyPaths.length ? ` ${readonlyPaths.length} path${readonlyPaths.length === 1 ? "" : "s"} read-only.` : "");

  const hosts = [...new Set([...strs(egress.allow), ...secrets.flatMap((s) => s.hosts)])];
  const open = egress.default === "allow";
  const network = open
    ? "Open to the internet."
    : hosts.length
      ? `Blocked, except ${hosts.length} host${hosts.length === 1 ? "" : "s"}.`
      : "Blocked entirely.";

  const isolation = runtime.isolation === "gvisor" ? "gVisor sandbox" : "Docker container";
  const parts = [isolation];
  if (typeof runtime.image === "string") parts.push(runtime.image);
  if (typeof res.cpus === "number") parts.push(`${res.cpus} CPU${res.cpus === 1 ? "" : "s"}`);
  if (res.memory) parts.push(memory(res.memory));
  if (res.timeout) parts.push(`stops after ${duration(res.timeout)}`);

  const ports = preview.ports;
  const previews =
    ports === "auto"
      ? "Dev servers the agent starts open in the preview pane."
      : Array.isArray(ports) && ports.length
        ? `Ports ${ports.map((p) => (typeof p === "object" ? String(obj(p).port) : String(p))).join(", ")} open in the preview pane.`
        : "Off.";

  return {
    files,
    readonlyPaths,
    network,
    hosts,
    localNetwork: egress.privateNetworks === "allow",
    secrets,
    machine: parts.join(", ") + ".",
    previews,
  };
}
