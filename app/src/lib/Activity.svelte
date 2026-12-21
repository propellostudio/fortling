<script lang="ts">
  // The session log (M6): commands, workspace file changes, network requests
  // and secret use, newest at the bottom. Blocked requests offer "Allow this
  // host", which shows the agent.yaml change before writing it. Entries from
  // the sandbox are untrusted text: rendered as text only.
  import { backend, type AllowPreview, type LogCategory, type LogEntry } from "./backend";

  let {
    session,
    repo,
    profile,
    onAllowed,
  }: { session: string; repo: string; profile: string | null; onAllowed: () => void } = $props();

  const filters: [LogCategory | null, string][] = [
    [null, "All"],
    ["command", "Commands"],
    ["file", "Files"],
    ["network", "Network"],
    ["secret", "Secrets"],
    ["blocked", "Blocked"],
  ];
  const POLL_MS = 2000;

  let filter = $state<LogCategory | null>(null);
  let entries = $state<LogEntry[]>([]);
  let error = $state<string | null>(null);
  let list = $state<HTMLDivElement | null>(null);
  let edit = $state<AllowPreview | null>(null);
  let saving = $state(false);

  async function refresh() {
    try {
      const atBottom = !list || list.scrollHeight - list.scrollTop - list.clientHeight < 24;
      entries = await backend.sessionLog(session, 500, filter);
      error = null;
      if (atBottom) requestAnimationFrame(() => list && (list.scrollTop = list.scrollHeight));
    } catch (e) {
      error = String(e);
    }
  }

  $effect(() => {
    void filter;
    void session;
    refresh();
    const t = setInterval(refresh, POLL_MS);
    return () => clearInterval(t);
  });

  const str = (e: LogEntry, k: string) => (typeof e[k] === "string" ? (e[k] as string) : "");

  function time(ts: number): string {
    return new Date(ts).toLocaleTimeString([], { hour12: false });
  }

  function label(e: LogEntry): string {
    switch (e.kind) {
      case "dns":
      case "tls":
      case "http":
        return e.allowed === false ? "blocked" : (e.secrets as string[] | undefined)?.length ? "secret" : "network";
      case "command":
        return "command";
      case "file":
        return "file";
      default:
        return e.kind;
    }
  }

  function text(e: LogEntry): string {
    switch (e.kind) {
      case "dns":
        return `DNS ${str(e, "qtype")} ${str(e, "name")}`;
      case "tls":
        return `TLS ${str(e, "host") || "?"}${e.mode ? ` (${str(e, "mode")})` : ""}`;
      case "http": {
        const secrets = (e.secrets as string[] | undefined) ?? [];
        const sec = secrets.length ? ` · secret ${secrets.join(", ")} added` : "";
        return `${str(e, "method")} ${str(e, "host")}${str(e, "path")}${e.status ? ` → ${e.status}` : ""}${sec}`;
      }
      case "command": {
        const who = e.source === "sandbox" ? "shell" : e.via === "exec" ? "fortling exec" : "agent";
        const ev = e.event === "started" ? " (started)" : e.event === "exited" ? ` (exited ${e.exit ?? ""})` : "";
        return `${who}: ${str(e, "cmd")}${ev}`;
      }
      case "file":
        return typeof e.count === "number"
          ? `${e.count} changes under ${str(e, "path")}`
          : `${str(e, "op")} ${str(e, "path")}`;
      case "warning":
        return str(e, "message");
      default:
        return JSON.stringify(e);
    }
  }

  /** The host a blocked request was for, if it can be allowed. */
  function blockedHost(e: LogEntry): string | null {
    if (e.allowed !== false) return null;
    const h = (str(e, "name") || str(e, "host")).replace(/\.$/, "").toLowerCase();
    return /^[a-z0-9-]+(\.[a-z0-9-]+)+$/.test(h) ? h : null;
  }

  async function allow(host: string) {
    error = null;
    try {
      edit = await backend.allowHostPreview(repo, profile, host);
    } catch (e) {
      error = String(e);
    }
  }

  async function save() {
    if (!edit) return;
    saving = true;
    try {
      await backend.allowHostSave(repo, profile, edit.host, edit.before);
      edit = null;
      // Widening: `up` shows it for approval before it applies.
      onAllowed();
    } catch (e) {
      error = String(e);
    } finally {
      saving = false;
    }
  }
</script>

<div class="activity">
  <div class="filters" role="tablist" aria-label="Filter the session log">
    {#each filters as [f, name]}
      <button role="tab" aria-selected={filter === f} class:active={filter === f} onclick={() => (filter = f)}>{name}</button>
    {/each}
  </div>
  {#if error}<p class="error">{error}</p>{/if}
  {#if edit}
    <div class="edit" role="dialog" aria-label="Allow {edit.host}">
      <p>Allow <code>{edit.host}</code>: this change to agent.yaml. It widens access, so Start asks you to approve it.</p>
      <pre>{#each edit.diff as d}<span class={d.op === "+" ? "add" : d.op === "-" ? "del" : ""}>{d.op} {d.text}
</span>{/each}</pre>
      <div class="actions">
        <button onclick={save} disabled={saving}>{saving ? "Saving…" : "Save agent.yaml"}</button>
        <button onclick={() => (edit = null)} disabled={saving}>Cancel</button>
      </div>
    </div>
  {:else}
    <div class="list" bind:this={list}>
      {#if entries.length === 0}
        <p class="placeholder">Nothing logged yet.</p>
      {/if}
      {#each entries as e}
        {@const host = blockedHost(e)}
        <div class="row {label(e)}" title={e.source === "sandbox" ? "Reported from inside the sandbox" : ""}>
          <span class="time">{time(e.ts)}</span>
          <span class="tag">{label(e)}</span>
          <span class="text">{text(e)}</span>
          {#if e.rule && e.allowed === false}<span class="rule">{str(e, "rule")}</span>{/if}
          {#if host}<button class="link" onclick={() => allow(host)}>Allow this host</button>{/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .activity {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .filters {
    display: flex;
    gap: 4px;
    margin-bottom: 6px;
  }
  .filters button {
    font-size: 12px;
    padding: 1px 8px;
  }
  .filters button.active {
    font-weight: 600;
  }
  .list {
    flex: 1;
    overflow: auto;
    font-size: 12px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
  }
  .row {
    display: flex;
    gap: 8px;
    align-items: baseline;
    padding: 1px 0;
    border-bottom: 1px solid var(--border);
  }
  .time {
    color: var(--muted);
    flex: none;
  }
  .tag {
    flex: none;
    min-width: 56px;
    text-transform: uppercase;
    font-size: 10px;
    color: var(--muted);
  }
  .row.blocked .tag {
    color: var(--danger);
  }
  .row.secret .tag {
    color: var(--warn);
  }
  .text {
    flex: 1;
    white-space: pre-wrap;
    word-break: break-all;
  }
  .rule {
    color: var(--muted);
    flex: none;
    max-width: 40%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  button.link {
    flex: none;
    font-size: 11px;
    padding: 0 6px;
  }
  .edit pre {
    font-size: 12px;
    padding: 6px;
    border: 1px solid var(--border);
    overflow: auto;
  }
  .add {
    color: #2e7d32;
  }
  .del {
    color: var(--danger);
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  .error {
    color: var(--danger);
    white-space: pre-wrap;
    margin: 0 0 4px;
  }
  .placeholder {
    color: var(--muted);
  }
</style>
