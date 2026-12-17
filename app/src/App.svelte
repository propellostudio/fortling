<script lang="ts">
  import { backend, layerLabel, type ResolvedView } from "./lib/backend";

  let repo = $state("");
  let profile = $state("");
  let view = $state<ResolvedView | null>(null);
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

  async function open(e: SubmitEvent) {
    e.preventDefault();
    loading = true;
    error = null;
    try {
      view = await backend.resolveSpec(repo, profile || null);
    } catch (err) {
      view = null;
      error = String(err);
    } finally {
      loading = false;
    }
  }
</script>

<div class="shell">
  <header>
    <form onsubmit={open}>
      <input placeholder="Repository path" bind:value={repo} required />
      <input placeholder="Profile (optional)" bind:value={profile} class="narrow" />
      <button type="submit" disabled={loading}>{loading ? "Opening…" : "Open"}</button>
    </form>
  </header>

  <main>
    <section class="terminal" aria-label="Agent terminal">
      <p class="placeholder">The agent terminal appears here (M3).</p>
    </section>
    <section class="preview" aria-label="Preview">
      <p class="placeholder">Previews of dev servers appear here (M4).</p>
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
  }
  section,
  footer {
    padding: 12px;
    overflow: auto;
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
