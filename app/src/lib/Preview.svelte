<script module lang="ts">
  // Outlives the pane: the native webview keeps its page while the pane is away.
  const loaded: Loaded = new Map();
</script>

<script lang="ts">
  // The preview pane. The previewed app never runs in this webview: the host
  // draws a separate, IPC-less webview over the `.viewport` box below and
  // keeps it in place as the layout changes.
  import { onDestroy, onMount } from "svelte";
  import { backend, type Bounds, type Preview } from "./backend";
  import { isStale, type Loaded } from "./reload";

  let { session }: { session: string } = $props();

  let previews = $state<Preview[]>([]);
  let selected = $state<number | null>(null);
  let error = $state<string | null>(null);
  let viewport: HTMLDivElement;
  let shown: string | null = null;
  let timer: ReturnType<typeof setInterval> | undefined;
  let observer: ResizeObserver | undefined;
  let alive = true;

  let current = $derived(previews.find((p) => p.port === selected) ?? null);

  function bounds(): Bounds {
    const r = viewport.getBoundingClientRect();
    return { x: r.left, y: r.top, width: r.width, height: r.height, viewportHeight: window.innerHeight };
  }

  async function refresh() {
    try {
      const list = await backend.previewList(session);
      if (!alive) return;
      previews = list.previews;
      error = null;
      if (selected === null || !previews.some((p) => p.port === selected)) {
        selected = previews[0]?.port ?? null;
      }
      const now = previews.find((p) => p.port === selected);
      if (now && isStale(loaded, now)) await backend.previewReload();
    } catch (e) {
      if (alive) error = String(e);
    }
  }

  // Keep the native webview in step with the selection.
  $effect(() => {
    const url = current?.url ?? null;
    if (!alive || url === shown) return;
    shown = url;
    const op = url ? backend.previewShow(url, bounds()) : backend.previewHide();
    op.catch((e) => (error = String(e)));
  });

  function place() {
    if (shown) backend.previewBounds(bounds()).catch(() => {});
  }

  async function toggleRewrite() {
    if (!current) return;
    try {
      const updated = await backend.previewSetRewrite(session, current.port, !current.rewrite_host);
      previews = previews.map((p) => (p.port === updated.port ? updated : p));
      await backend.previewReload();
    } catch (e) {
      error = String(e);
    }
  }

  onMount(() => {
    refresh();
    timer = setInterval(refresh, 2000);
    observer = new ResizeObserver(place);
    observer.observe(viewport);
    window.addEventListener("resize", place);
  });

  onDestroy(() => {
    alive = false;
    clearInterval(timer);
    observer?.disconnect();
    window.removeEventListener("resize", place);
    backend.previewHide().catch(() => {});
  });
</script>

<div class="preview">
  <div class="bar">
    <button class="iconbtn" aria-label="Reload" disabled={!current} onclick={() => backend.previewReload().catch((e) => (error = String(e)))}>
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M20 11a8 8 0 10-2.3 5.7M20 4v7h-7"></path></svg>
    </button>
    {#if previews.length}
      <select aria-label="Dev server" class="mono" bind:value={selected}>
        {#each previews as p (p.port)}<option value={p.port}>:{p.port}</option>{/each}
      </select>
    {:else}
      <span class="muted waiting">Waiting for a dev server</span>
    {/if}
    <span class="spacer"></span>
    {#if current}
      <label title="Send Host: localhost:{current.port} to the dev server. Turn off for apps that need their real origin.">
        <input type="checkbox" checked={current.rewrite_host} onchange={toggleRewrite} />
        Rewrite host
      </label>
      <button class="btn small" onclick={() => backend.previewOpenExternal(current!.url).catch((e) => (error = String(e)))}>
        Open in browser
      </button>
    {/if}
  </div>
  {#if error}<p class="error">{error}</p>{/if}
  <div class="viewport" bind:this={viewport}>
    {#if !current}
      <p class="placeholder">
        No dev server yet. When the agent starts one (for example <code>npm run dev</code>), it appears here.
      </p>
    {/if}
  </div>
</div>

<style>
  .preview {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .bar {
    height: 44px;
    flex: none;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 10px;
    border-bottom: 1px solid var(--border-soft);
    background: var(--surface);
    font-size: 12px;
  }
  .bar select {
    min-height: 32px;
    min-width: 120px;
    font-size: 13px;
  }
  .waiting {
    font-size: 13px;
  }
  .spacer {
    flex: 1;
  }
  label {
    display: flex;
    align-items: center;
    gap: 4px;
    color: var(--muted);
  }
  .viewport {
    flex: 1;
    min-height: 0;
  }
  .placeholder {
    max-width: 340px;
    margin: 0 auto;
    padding: 48px 24px;
    text-align: center;
    line-height: 1.55;
    color: var(--muted);
  }
  .error {
    margin: 4px 10px;
    font-size: 12px;
  }
</style>
