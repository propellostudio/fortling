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
  import Icon from "./Icon.svelte";

  let {
    session,
    covered,
    onAsk,
  }: {
    session: string;
    /** Something is drawn over the pane: the webview would show through it. */
    covered: boolean;
    onAsk: () => void;
  } = $props();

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
    const url = covered ? null : (current?.url ?? null);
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
  {#if current}
    <div class="bar">
      <button class="iconbtn" aria-label="Reload" title="Reload" onclick={() => backend.previewReload().catch((e) => (error = String(e)))}>
        <Icon name="reload" size={15} />
      </button>
      {#if previews.length > 1}
        <select aria-label="Dev server" class="mono" bind:value={selected}>
          {#each previews as p (p.port)}<option value={p.port}>localhost:{p.port}</option>{/each}
        </select>
      {:else}
        <span class="address mono">localhost:{current.port}</span>
      {/if}
      <span class="spacer"></span>
      <label title="Send Host: localhost:{current.port} to the dev server. Turn off for apps that need their real origin.">
        <input type="checkbox" checked={current.rewrite_host} onchange={toggleRewrite} />
        Rewrite host
      </label>
      <button
        class="iconbtn"
        aria-label="Open in browser"
        title="Open in browser"
        onclick={() => backend.previewOpenExternal(current!.url).catch((e) => (error = String(e)))}
      >
        <Icon name="external" size={15} />
      </button>
    </div>
  {/if}
  {#if error}<p class="error">{error}</p>{/if}
  <div class="viewport" class:live={!!current} bind:this={viewport}>
    {#if !current}
      <div class="placeholder">
        <h3>No dev server yet</h3>
        <p>When the agent starts one, its page opens here and reloads as the code changes.</p>
        <button class="btn" onclick={onAsk}>Ask the agent to start it</button>
      </div>
    {/if}
  </div>
</div>

<style>
  .preview {
    flex: 1;
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  .bar {
    flex: none;
    height: 40px;
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 0 8px;
    font-size: 12px;
  }
  .bar select,
  .address {
    display: flex;
    align-items: center;
    min-width: 0;
    height: 26px;
    min-height: 26px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: 6px;
    background: var(--sunken);
    font-size: 12px;
  }
  .spacer {
    flex: 1;
  }
  label {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--muted);
    white-space: nowrap;
  }
  input {
    margin: 0;
    accent-color: var(--accent);
  }
  .viewport {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  /* Keeps the webview inside the pane's rounded corners. */
  .viewport.live {
    margin: 0 8px 8px;
    background: var(--sunken);
  }
  .placeholder {
    max-width: 320px;
    margin: auto;
    padding: 24px;
    text-align: center;
  }
  h3 {
    margin: 0;
    font-size: 14px;
    font-weight: 600;
  }
  .placeholder p {
    margin: 6px 0 16px;
    line-height: 1.55;
    color: var(--muted);
  }
  .error {
    margin: 4px 12px;
    font-size: 12px;
  }
</style>
