<script lang="ts">
  // The preview pane. The previewed app never runs in this webview: the host
  // draws a separate, IPC-less webview over the `.viewport` box below and
  // keeps it in place as the layout changes.
  import { onDestroy, onMount } from "svelte";
  import { backend, type Bounds, type Preview } from "./backend";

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
    return { x: r.left, y: r.top, width: r.width, height: r.height };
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
    {#each previews as p (p.port)}
      <button class:active={p.port === selected} onclick={() => (selected = p.port)} title={p.url}>
        :{p.port}
      </button>
    {/each}
    {#if current}
      <span class="spacer"></span>
      <label title="Send Host: localhost:{current.port} to the dev server. Turn off for apps that need their real origin.">
        <input type="checkbox" checked={current.rewrite_host} onchange={toggleRewrite} />
        Rewrite host
      </label>
      <button onclick={() => backend.previewReload().catch((e) => (error = String(e)))}>Reload</button>
      <button onclick={() => backend.previewOpenExternal(current!.url).catch((e) => (error = String(e)))}>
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
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border);
    font-size: 12px;
  }
  .bar button.active {
    font-weight: 600;
    text-decoration: underline;
  }
  .spacer {
    flex: 1;
  }
  label {
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .viewport {
    flex: 1;
    min-height: 0;
  }
  .placeholder {
    padding: 12px;
    color: var(--muted);
  }
  .error {
    margin: 4px 8px;
    color: var(--danger);
    font-size: 12px;
    white-space: pre-wrap;
  }
</style>
