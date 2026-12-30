<script lang="ts">
  // The session log (M6): commands, workspace file changes, network requests
  // and secret use, newest at the bottom. Blocked hosts are listed first, with
  // "Allow", which shows the agent.yaml change before writing it. Entries from
  // the sandbox are untrusted text: rendered as text only.
  import { entryText, groupEntries, searchGroups, type BlockedHost, type EntryType } from "./activity";
  import { backend, type AllowPreview, type LogCategory, type LogEntry } from "./backend";
  import Icon from "./Icon.svelte";

  let {
    session,
    repo,
    profile,
    blocked,
    onIgnore,
    onAllowed,
    onGithub,
  }: {
    session: string;
    repo: string;
    profile: string | null;
    blocked: BlockedHost[];
    onIgnore: (host: string) => void;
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
  const typeNames: Record<EntryType, string> = {
    command: "Command",
    file: "File",
    network: "Network",
    secret: "Secret used",
    blocked: "Blocked",
    warning: "Warning",
  };
  const POLL_MS = 2000;
  const SHOWN_BLOCKED = 3;

  let filter = $state<LogCategory | null>(null);
  let query = $state("");
  let entries = $state<LogEntry[]>([]);
  let error = $state<string | null>(null);
  let list = $state<HTMLDivElement | null>(null);
  let edit = $state<AllowPreview | null>(null);
  let saving = $state(false);
  let allBlocked = $state(false);
  let expanded = $state<Record<string, boolean>>({});

  let groups = $derived(searchGroups(groupEntries(entries), query));
  let shownBlocked = $derived(allBlocked ? blocked : blocked.slice(0, SHOWN_BLOCKED));

  async function refresh() {
    const wanted = filter;
    try {
      const atBottom = !list || list.scrollHeight - list.scrollTop - list.clientHeight < 24;
      const next = await backend.sessionLog(session, 500, wanted);
      if (wanted !== filter) return;
      entries = next;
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

  function time(ts: number): string {
    return new Date(ts).toLocaleTimeString([], { hour12: false });
  }

  const isGithub = (host: string) => host === "github.com" || host === "api.github.com";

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
  {#if edit}
    <div class="edit" role="dialog" aria-label="Allow {edit.host}">
      <h3>Allow <code>{edit.host}</code>?</h3>
      <p class="muted">
        This changes agent.yaml. It gives the sandbox more access, so you approve it once more before it applies.
      </p>
      <pre>{#each edit.diff as d}<span class={d.op === "+" ? "add" : d.op === "-" ? "del" : ""}>{d.op} {d.text}
</span>{/each}</pre>
      {#if error}<p class="error">{error}</p>{/if}
      <div class="actions">
        <button class="btn" onclick={() => (edit = null)} disabled={saving}>Cancel</button>
        <button class="btn primary" onclick={save} disabled={saving}>{saving ? "Saving…" : "Save agent.yaml"}</button>
      </div>
    </div>
  {:else}
    {#if blocked.length}
      <section class="blocked" aria-label="Blocked hosts">
        <h3><Icon name="blocked" size={14} />{blocked.length} {blocked.length === 1 ? "host" : "hosts"} blocked</h3>
        {#each shownBlocked as b (b.host)}
          <div class="host" title={b.rule}>
            <span class="mono">{b.host}</span>
            <span class="muted count">{b.count} {b.count === 1 ? "request" : "requests"}</span>
            <button class="btn small quiet" onclick={() => onIgnore(b.host)}>Ignore</button>
            {#if onGithub && isGithub(b.host)}
              <button class="btn small" onclick={onGithub}>Connect GitHub…</button>
            {:else}
              <button class="btn small" onclick={() => allow(b.host)}>Allow…</button>
            {/if}
          </div>
        {/each}
        {#if blocked.length > SHOWN_BLOCKED}
          <button class="linkbtn" onclick={() => (allBlocked = !allBlocked)}>
            {allBlocked ? "Show fewer" : `Show ${blocked.length - SHOWN_BLOCKED} more`}
          </button>
        {/if}
      </section>
    {/if}
    <div class="tools">
      <div class="filters" role="group" aria-label="Filter the session log">
        {#each filters as [f, name]}
          <button aria-pressed={filter === f} onclick={() => (filter = f)}>{name}</button>
        {/each}
      </div>
      <label class="search">
        <Icon name="search" size={14} />
        <span class="visually-hidden">Search activity</span>
        <input type="search" placeholder="Search" bind:value={query} />
      </label>
    </div>
    {#if error}<p class="error pad">{error}</p>{/if}
    <div class="list" bind:this={list}>
      {#each groups as g (g.key)}
        <button
          class="row {g.type}"
          aria-expanded={!!expanded[g.key]}
          title={g.entries.some((e) => e.source === "sandbox") ? "Reported from inside the sandbox" : undefined}
          onclick={() => (expanded[g.key] = !expanded[g.key])}
        >
          <span class="icon" title={typeNames[g.type]}><Icon name={g.type} size={14} /></span>
          <span class="visually-hidden">{typeNames[g.type]}</span>
          <span class="mono title">{g.title}</span>
          <span class="detail">{g.detail}{g.entries.length > 1 ? ` · ${g.entries.length}×` : ""}</span>
          <span class="mono time">{time(g.ts)}</span>
        </button>
        {#if expanded[g.key]}
          <div class="raw mono">
            {#each g.entries as e}
              <div><span class="time">{time(e.ts)}</span><span>{entryText(e)}</span></div>
            {/each}
          </div>
        {/if}
      {:else}
        <p class="placeholder">
          {query ? `Nothing matches “${query}”.` : filter ? "Nothing of this kind yet." : "Nothing logged yet."}
        </p>
      {/each}
    </div>
  {/if}
</div>

<style>
  .activity {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  h3 {
    margin: 0;
    font-size: 13px;
    font-weight: 600;
  }
  .blocked {
    flex: none;
    margin: 12px 12px 0;
    padding: 10px 12px;
    border: 1px solid var(--warn-border);
    border-radius: 8px;
    background: var(--warn-soft);
  }
  .blocked h3 {
    display: flex;
    align-items: center;
    gap: 7px;
    margin-bottom: 4px;
    color: var(--warn);
  }
  .host {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: 32px;
  }
  .host .mono {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .count {
    flex: 1;
    padding-left: 4px;
    font-size: 12px;
    white-space: nowrap;
  }
  .tools {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    padding: 12px;
  }
  .filters {
    display: flex;
    flex-wrap: wrap;
    gap: 2px;
  }
  .filters button {
    height: 26px;
    padding: 0 9px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--muted);
    font-size: 12px;
    font-weight: 500;
    cursor: pointer;
  }
  .filters button:hover {
    color: var(--fg);
  }
  .filters button[aria-pressed="true"] {
    background: var(--hover);
    color: var(--fg);
  }
  .search {
    flex: 1 1 120px;
    display: flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 8px;
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--muted);
  }
  .search:focus-within {
    border-color: var(--accent);
  }
  .search input:not([type="radio"]):not([type="checkbox"]) {
    flex: 1;
    min-width: 0;
    min-height: 0;
    padding: 0;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--fg);
    font-size: 12px;
  }
  .list {
    flex: 1;
    overflow: auto;
    padding: 0 6px 8px;
  }
  .row {
    display: grid;
    grid-template-columns: 16px minmax(60px, max-content) minmax(0, 1fr) auto;
    align-items: center;
    gap: 10px;
    width: 100%;
    height: 28px;
    padding: 0 8px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  .row:hover,
  .row[aria-expanded="true"] {
    background: var(--hover);
  }
  .icon {
    color: var(--muted);
  }
  .row.secret .icon {
    color: var(--accent);
  }
  .row.blocked .icon,
  .row.warning .icon {
    color: var(--warn);
  }
  /* The blocked card's frame is not the blocked row's. */
  .row.blocked {
    margin: 0;
    border: 0;
    background: transparent;
  }
  .row.blocked:hover,
  .row.blocked[aria-expanded="true"] {
    background: var(--hover);
  }
  .title,
  .detail {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .detail {
    font-size: 12px;
    color: var(--muted);
  }
  .time {
    font-size: 11.5px;
    color: var(--muted);
  }
  .raw {
    margin: 2px 8px 8px 34px;
    font-size: 12px;
    line-height: 1.7;
  }
  .raw div {
    display: flex;
    gap: 12px;
    overflow-wrap: anywhere;
  }
  .edit {
    padding: 16px;
    overflow: auto;
  }
  .edit p {
    margin: 6px 0 12px;
  }
  .edit pre {
    margin: 0 0 12px;
    padding: 10px 12px;
    border-radius: 8px;
    background: var(--sunken);
    line-height: 1.6;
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
  .pad {
    margin: 0;
    padding: 0 14px 8px;
  }
  .placeholder {
    margin: 0;
    padding: 24px 14px;
    text-align: center;
    color: var(--muted);
  }
</style>
