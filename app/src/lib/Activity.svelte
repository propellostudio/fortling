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
    onGithub,
  }: {
    session: string;
    repo: string;
    profile: string | null;
    onAllowed: () => void;
    /** Set when the project's GitHub repository is not connected. */
    onGithub?: () => void;
  } = $props();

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
      case "attach":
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
      case "attach":
        return `attached ${str(e, "path")}`;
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
      <p>
        Allow <code>{edit.host}</code> with this change to agent.yaml. It gives the sandbox more access, so the next
        Start asks you to approve it.
      </p>
      <pre>{#each edit.diff as d}<span class={d.op === "+" ? "add" : d.op === "-" ? "del" : ""}>{d.op} {d.text}
</span>{/each}</pre>
      <div class="actions">
        <button class="btn" onclick={() => (edit = null)} disabled={saving}>Cancel</button>
        <button class="btn primary" onclick={save} disabled={saving}>{saving ? "Saving…" : "Save agent.yaml"}</button>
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
          <span class="time mono">{time(e.ts)}</span>
          <span class="tag">{label(e)}</span>
          <span class="text">
            <span class="mono">{text(e)}</span>
            {#if e.rule && e.allowed === false}<span class="rule">{str(e, "rule")}</span>{/if}
          </span>
          {#if onGithub && (host === "github.com" || host === "api.github.com")}
            <button class="btn small" onclick={onGithub}>Connect GitHub…</button>
          {:else if host}
            <button class="btn small" onclick={() => allow(host)}>Allow this host…</button>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  .activity {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }
  .filters {
    display: flex;
    gap: 6px;
    padding: 10px 16px 8px;
    flex-wrap: wrap;
  }
  .filters button {
    height: 28px;
    padding: 0 10px;
    border-radius: 14px;
    border: 1px solid var(--field-border);
    background: var(--surface);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
  }
  .filters button.active {
    border-color: var(--fg);
    background: var(--fg);
    color: var(--bg);
  }
  .list {
    flex: 1;
    overflow: auto;
    font-size: 13px;
  }
  .row {
    display: grid;
    grid-template-columns: 72px 80px minmax(0, 1fr) auto;
    gap: 12px;
    align-items: center;
    padding: 7px 16px;
    border-bottom: 1px solid var(--border-soft);
  }
  .row.blocked {
    background: var(--warn-soft);
  }
  .time {
    font-size: 12px;
    color: var(--muted);
  }
  .tag {
    text-transform: capitalize;
    color: var(--muted);
  }
  .row.blocked .tag {
    font-weight: 600;
    color: var(--warn);
  }
  .row.secret .tag {
    color: var(--accent);
  }
  .text {
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .text .mono {
    font-size: 12px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .rule {
    font-size: 12px;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .edit {
    padding: 0 16px 12px;
    overflow: auto;
  }
  .edit p {
    margin: 0 0 8px;
  }
  .edit pre {
    margin: 0 0 10px;
    padding: 8px 10px;
    border-radius: 8px;
    background: var(--sunken);
    overflow: auto;
  }
  .add {
    color: var(--ok);
  }
  .del {
    color: var(--danger);
  }
  .actions {
    display: flex;
    justify-content: flex-end;
    gap: 8px;
  }
  .error {
    margin: 0 16px 4px;
  }
  .placeholder {
    padding: 0 16px;
    color: var(--muted);
  }
</style>
