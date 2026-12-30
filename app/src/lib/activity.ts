// The session log in the words the app shows: one line per entry, repeated
// requests grouped, and the hosts that were blocked. Entries from the sandbox
// are untrusted text. Pure, so it is unit-tested (tests/activity.test.ts).
import type { LogEntry } from "./backend";

export type EntryType = "command" | "file" | "network" | "secret" | "blocked" | "warning";

export interface Group {
  key: string;
  type: EntryType;
  title: string;
  detail: string;
  /** The latest entry's time. */
  ts: number;
  entries: LogEntry[];
}

export interface BlockedHost {
  host: string;
  count: number;
  ts: number;
  rule: string;
}

const str = (e: LogEntry, k: string) => (typeof e[k] === "string" ? (e[k] as string) : "");
const secrets = (e: LogEntry) => (Array.isArray(e.secrets) ? (e.secrets as string[]) : []);
const isNetwork = (e: LogEntry) => e.kind === "dns" || e.kind === "tls" || e.kind === "http";
const hostOf = (e: LogEntry) => (str(e, "name") || str(e, "host")).replace(/\.$/, "").toLowerCase();

export function entryType(e: LogEntry): EntryType {
  if (isNetwork(e)) return e.allowed === false ? "blocked" : secrets(e).length ? "secret" : "network";
  if (e.kind === "command") return "command";
  return e.kind === "file" || e.kind === "attach" ? "file" : "warning";
}

const commandSource = (e: LogEntry) => (e.source === "sandbox" ? "shell" : e.via === "exec" ? "fortling exec" : "agent");

/** An entry in one line, with everything it says. */
export function entryText(e: LogEntry): string {
  switch (e.kind) {
    case "dns":
      return `DNS ${str(e, "qtype")} ${str(e, "name")}`;
    case "tls":
      return `TLS ${str(e, "host") || "?"}${e.mode ? ` (${str(e, "mode")})` : ""}`;
    case "http": {
      const added = secrets(e).length ? ` · secret ${secrets(e).join(", ")} added` : "";
      return `${str(e, "method")} ${str(e, "host")}${str(e, "path")}${e.status ? ` → ${e.status}` : ""}${added}`;
    }
    case "command": {
      const ev = e.event === "started" ? " (started)" : e.event === "exited" ? ` (exited ${e.exit ?? ""})` : "";
      return `${commandSource(e)}: ${str(e, "cmd")}${ev}`;
    }
    case "file":
      return typeof e.count === "number"
        ? `${e.count} changes under ${str(e, "path")}`
        : `${str(e, "op")} ${str(e, "path")}`;
    case "attach":
      return `attached ${str(e, "path")}`;
    case "warning":
      return str(e, "message");
    default:
      return JSON.stringify(e);
  }
}

function describe(e: LogEntry): { title: string; detail: string } {
  if (e.kind === "command") {
    // What the sandbox reports about itself needs no "shell" on every row.
    const who = e.source === "sandbox" ? "" : commandSource(e);
    const ev = e.event === "started" ? "started" : e.event === "exited" ? `exited ${e.exit ?? ""}`.trim() : "";
    return { title: str(e, "cmd"), detail: [who, ev].filter(Boolean).join(" · ") };
  }
  if (e.kind === "file" && typeof e.count !== "number") return { title: str(e, "path"), detail: str(e, "op") };
  if (e.kind === "attach") return { title: str(e, "path"), detail: "attached" };
  return { title: entryText(e), detail: "" };
}

function hostDetail(type: EntryType, entries: LogEntry[]): string {
  if (type === "secret") return `${[...new Set(entries.flatMap(secrets))].join(", ")} added`;
  if (type === "blocked") return str(entries[entries.length - 1], "rule") || "blocked";
  return [...new Set(entries.map((e) => (e.kind === "http" ? "HTTP" : e.kind.toUpperCase())))].join(" · ");
}

/** Requests for one host become one row until something else happens; other
 * entries only join an identical neighbour. */
export function groupEntries(entries: LogEntry[]): Group[] {
  const groups: Group[] = [];
  let hosts = new Map<string, Group>();
  for (const e of entries) {
    const type = entryType(e);
    const host = isNetwork(e) ? hostOf(e) : "";
    if (host) {
      const id = `${type}:${host}`;
      const g = hosts.get(id);
      if (g) {
        g.entries.push(e);
        g.ts = e.ts;
        g.detail = hostDetail(type, g.entries);
      } else {
        const added = { key: `${e.ts}:${id}`, type, title: host, detail: hostDetail(type, [e]), ts: e.ts, entries: [e] };
        hosts.set(id, added);
        groups.push(added);
      }
      continue;
    }
    hosts = new Map();
    const { title, detail } = describe(e);
    const last = groups[groups.length - 1];
    if (last && last.type === type && last.title === title && last.detail === detail) {
      last.entries.push(e);
      last.ts = e.ts;
    } else {
      groups.push({ key: `${e.ts}:${type}:${title}:${detail}`, type, title, detail, ts: e.ts, entries: [e] });
    }
  }
  // Keys must be unique for the list.
  const seen = new Map<string, number>();
  for (const g of groups) {
    const n = seen.get(g.key) ?? 0;
    seen.set(g.key, n + 1);
    if (n) g.key += `#${n}`;
  }
  return groups;
}

export function searchGroups(groups: Group[], query: string): Group[] {
  const q = query.trim().toLowerCase();
  if (!q) return groups;
  return groups.filter((g) => [g.title, g.detail, ...g.entries.map(entryText)].some((t) => t.toLowerCase().includes(q)));
}

/** An agent.yaml host pattern: exact, `*.suffix` or `*`. */
function matches(pattern: string, host: string): boolean {
  const p = pattern.toLowerCase();
  return p === "*" || p === host || (p.startsWith("*.") && host.endsWith(p.slice(1)));
}

/** Blocked hosts that could be allowed, latest first: not those agent.yaml now
 * allows, nor those the person ignored. */
export function blockedHosts(entries: LogEntry[], allowed: string[], ignored: Set<string>): BlockedHost[] {
  const hosts = new Map<string, BlockedHost>();
  for (const e of entries) {
    if (e.allowed !== false) continue;
    const host = hostOf(e);
    if (!/^[a-z0-9-]+(\.[a-z0-9-]+)+$/.test(host) || ignored.has(host) || allowed.some((p) => matches(p, host))) continue;
    const h = hosts.get(host);
    hosts.set(host, {
      host,
      count: (h?.count ?? 0) + 1,
      ts: Math.max(h?.ts ?? 0, e.ts),
      rule: str(e, "rule") || h?.rule || "",
    });
  }
  return [...hosts.values()].sort((a, b) => b.ts - a.ts);
}
