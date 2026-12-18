<script lang="ts">
  import { backend, layerLabel, type Change, type ResolvedView, type SessionStatus } from "./lib/backend";
  import Preview from "./lib/Preview.svelte";
  import Terminal from "./lib/Terminal.svelte";

  let repo = $state("");
  let profile = $state("");
  let view = $state<ResolvedView | null>(null);
  let session = $state<SessionStatus | null>(null);
  let notes = $state<string[]>([]);
  let approval = $state<{ changes: Change[]; digest: string } | null>(null);
  let error = $state<string | null>(null);
  let loading = $state(false);

  // Leaf rows of the resolved view, in pointer order.
  let rows = $derived(
    view
      ? Object.entries(view.origins)
          .filter(([ptr]) => !/\/\d+$/.test(ptr))
          .sort(([a], [b]) => a.localeCompare(b))
      : [],
  );

  function valueAt(ptr: string): string {
    let v: unknown = view?.value;
    for (const seg of ptr.split("/").slice(1)) {
      const key = seg.replaceAll("~1", "/").replaceAll("~0", "~");
      v = (v as Record<string, unknown> | undefined)?.[key];
    }
    return typeof v === "string" ? v : JSON.stringify(v);
  }

  async function pick() {
    try {
      const dir = await backend.pickRepo();
      if (dir) {
        repo = dir;
        await start(null);
      }
    } catch (err) {
      error = String(err);
    }
  }

  async function open(e: SubmitEvent) {
    e.preventDefault();
    await start(null);
  }

  // `agentd up`, then the agent terminal. Widening changes wait for approval.
  async function start(approve: string | null) {
    loading = true;
    error = null;
    approval = null;
    const p = profile || null;
    try {
      view = await backend.resolveSpec(repo, p).catch(() => null);
      const r = await backend.openRepo(repo, p, approve);
      if (r.kind === "needsApproval") {
        approval = { changes: r.changes, digest: r.digest };
        return;
      }
      notes = [...r.actions.filter((a) => a !== "no changes"), ...r.warnings];
      session = r.session;
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }
</script>

<div class="shell">
  <header>
    <form onsubmit={open}>
      <button type="button" onclick={pick} disabled={loading}>Choose repository…</button>
      <input placeholder="Repository path" bind:value={repo} required />
      <input placeholder="Profile (optional)" bind:value={profile} class="narrow" />
      <button type="submit" disabled={loading}>{loading ? "Starting…" : "Start"}</button>
    </form>
    {#if session}
      <p class="session">
        <code>{session.id}</code> · {session.phase} · {session.image} · {session.isolation}
        {#each notes as n}<span class="note">{n}</span>{/each}
      </p>
    {/if}
  </header>

  <main>
    <section class="terminal" aria-label="Agent terminal">
      {#if approval}
        <div class="approval" role="dialog" aria-label="Approve access">
          <h2>This agent.yaml asks for more access</h2>
          <p>Review what the sandbox would be allowed to do before starting it.</p>
          <ul>
            {#each approval.changes as c}
              <li class={c.direction}>
                <span class="badge">{c.direction}</span>
                <code>{c.field}</code>
                {c.summary}
              </li>
            {/each}
          </ul>
          <div class="actions">
            <button onclick={() => start(approval!.digest)} disabled={loading}>Approve and start</button>
            <button onclick={() => (approval = null)} disabled={loading}>Cancel</button>
          </div>
        </div>
      {:else if session}
        {#key session.id}
          <Terminal session={session.id} />
        {/key}
      {:else}
        <p class="placeholder">Choose a repository with an agent.yaml to start its agent.</p>
      {/if}
    </section>
    <section class="preview" aria-label="Preview">
      {#if session && !approval}
        {#key session.id}
          <Preview session={session.id} />
        {/key}
      {:else}
        <p class="placeholder">Previews of dev servers appear here.</p>
      {/if}
    </section>
  </main>

  <footer aria-label="Resolved spec">
    {#if error}
      <p class="error">{error}</p>
    {:else if view}
      {#each view.warnings as w}
        <p class="warning">{w}</p>
      {/each}
      <table>
        <thead><tr><th>Field</th><th>Value</th><th>Set by</th></tr></thead>
        <tbody>
          {#each rows as [ptr, origin]}
            <tr>
              <td><code>{ptr}</code></td>
              <td><code>{valueAt(ptr)}</code></td>
              <td>
                {#if origin.history && origin.history.length > 1}
                  {origin.history.map(([l, op]) => `${layerLabel(l)} ${op}`).join(" → ")}
                {:else}
                  {layerLabel(origin.layer)}{origin.op ? ` ${origin.op}` : ""}
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {:else}
      <p class="placeholder">Open a repository with an agent.yaml to see its resolved spec.</p>
    {/if}
  </footer>
</div>

<style>
  .shell {
    display: grid;
    grid-template-rows: auto 1fr 35%;
    height: 100vh;
  }
  header {
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
  }
  .session {
    margin: 6px 0 0;
    font-size: 12px;
    color: var(--muted);
  }
  .note {
    margin-left: 10px;
    color: var(--warn);
  }
  .approval {
    padding: 16px;
    color: var(--term-fg);
  }
  .approval h2 {
    margin: 0 0 4px;
    font-size: 15px;
  }
  .approval ul {
    list-style: none;
    padding: 0;
  }
  .approval li {
    padding: 4px 0;
  }
  .badge {
    display: inline-block;
    min-width: 62px;
    font-size: 11px;
    text-transform: uppercase;
    opacity: 0.8;
  }
  .approval li.widen .badge {
    color: #ffd60a;
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  form {
    display: flex;
    gap: 8px;
  }
  input {
    flex: 1;
  }
  .narrow {
    flex: 0 0 180px;
  }
  main {
    display: grid;
    grid-template-columns: 1fr 1fr;
    min-height: 0;
  }
  .terminal {
    background: var(--term-bg);
    color: var(--term-fg);
    border-right: 1px solid var(--border);
    padding: 0;
    overflow: hidden;
  }
  .terminal .placeholder {
    padding: 12px;
  }
  section,
  footer {
    padding: 12px;
    overflow: auto;
  }
  section.preview {
    padding: 0;
    overflow: hidden;
  }
  footer {
    border-top: 1px solid var(--border);
  }
  .placeholder {
    color: var(--muted);
  }
  .terminal .placeholder {
    color: inherit;
    opacity: 0.6;
  }
  .error {
    color: var(--danger);
    white-space: pre-wrap;
  }
  .warning {
    color: var(--warn);
    margin: 0 0 4px;
  }
  table {
    border-collapse: collapse;
    width: 100%;
    font-size: 12px;
  }
  th,
  td {
    text-align: left;
    padding: 3px 8px;
    border-bottom: 1px solid var(--border);
  }
  th {
    color: var(--muted);
    font-weight: 500;
  }
</style>
