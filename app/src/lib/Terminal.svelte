<script lang="ts">
  // The agent's terminal. Everything written here comes from the sandbox and is
  // untrusted: links are inert, the clipboard is never written from the stream
  // (no OSC 52), and window-manipulation reports stay off (xterm's default).
  import { onDestroy, onMount } from "svelte";
  import { Terminal } from "@xterm/xterm";
  import { FitAddon } from "@xterm/addon-fit";
  import "@xterm/xterm/css/xterm.css";
  import { backend, type TermEvent } from "./backend";
  import { isShiftEnter, NEWLINE } from "./keys";

  let { session }: { session: string } = $props();

  let el: HTMLDivElement;
  let status = $state("connecting…");
  let running = $state(false);
  let exitCode = $state<number | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let noticeTimer: ReturnType<typeof setTimeout> | undefined;
  let attaching = false;
  /** Dropped files that may hold credentials, waiting for the person. */
  let ask = $state<{ paths: string[]; names: string[] } | null>(null);

  let term: Terminal;
  let fit: FitAddon;
  let handle: number | null = null;
  let disposed = false;
  let retry = 0;
  let observer: ResizeObserver;
  const encoder = new TextEncoder();
  const isMac = navigator.platform.toLowerCase().includes("mac");

  function decode(b64: string): Uint8Array {
    const bin = atob(b64);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  function onEvent(e: TermEvent) {
    switch (e.type) {
      case "attached":
        // The replay follows: start from a clean screen so a reattach does not
        // duplicate what is already shown.
        term.reset();
        running = e.state.running;
        exitCode = e.state.exit_code;
        status = running ? "running" : "exited";
        error = null;
        retry = 0;
        break;
      case "output":
        term.write(decode(e.data));
        break;
      case "started":
        running = true;
        exitCode = null;
        status = "running";
        break;
      case "exited":
        running = false;
        exitCode = e.code;
        status = "exited";
        break;
      case "error":
        error = e.message;
        break;
      case "closed":
        handle = null;
        if (!disposed) reconnect();
        break;
    }
  }

  async function connect() {
    try {
      handle = await backend.terminalAttach(session, term.cols, term.rows, onEvent);
    } catch (err) {
      error = String(err);
      reconnect();
    }
  }

  function reconnect() {
    if (disposed) return;
    status = "reconnecting…";
    const delay = Math.min(10_000, 500 * 2 ** retry++);
    setTimeout(() => {
      if (!disposed && handle === null) connect();
    }, delay);
  }

  function send(data: Uint8Array) {
    if (handle !== null) backend.terminalInput(handle, data).catch(() => {});
  }

  export function restart() {
    if (handle !== null && !running) backend.terminalRestart(handle).catch(() => {});
  }

  async function copySelection() {
    const text = term.getSelection();
    if (text) await navigator.clipboard.writeText(text);
  }

  // The agent cannot see the clipboard: copy its image or files into the sandbox
  // and paste their paths there. Enter stays with the person (D74). `text`: what
  // to paste if it holds no files.
  async function pasteClipboard(text: string) {
    if (attaching) return;
    if (!running) {
      say("Start the agent to attach something");
      return;
    }
    attaching = true;
    clearTimeout(noticeTimer);
    notice = text ? null : "Attaching…";
    let files: string[] = [];
    try {
      const p = await backend.pasteClipboard(session, text !== "");
      if (disposed) return;
      if (!running) {
        say("The agent stopped before anything was pasted");
      } else if (p.kind === "files") {
        files = p.paths;
      } else if (p.kind === "image") {
        pastePaths(p.attachment.path);
        say(`Attached ${p.attachment.name} (${size(p.attachment.bytes)})`);
      } else if (text) {
        term.paste(text);
      } else {
        say("Nothing to paste: no text, image or files on the clipboard");
      }
    } catch (err) {
      say(`Not attached: ${err}`);
    } finally {
      attaching = false;
    }
    if (files.length) await attach(files);
  }

  // The space keeps it apart from what is typed or attached next.
  function pastePaths(typed: string) {
    term.paste(`${typed} `);
  }

  async function pickFiles() {
    try {
      const paths = await backend.pickFiles();
      if (paths.length) await attach(paths);
    } catch (err) {
      say(`Not attached: ${err}`);
    }
    term.focus();
  }

  /** Files and folders the person dropped, pasted or chose: give them to the agent, paths at its prompt. */
  export async function attach(paths: string[], allowCredentials = false) {
    if (attaching) return;
    ask = null;
    if (!running) {
      say("Start the agent to attach files");
      return;
    }
    attaching = true;
    clearTimeout(noticeTimer);
    notice = "Attaching…";
    try {
      const r = await backend.attachPaths(session, paths, allowCredentials);
      if (disposed) return;
      if (r.kind === "mayHoldCredentials") {
        notice = null;
        ask = { paths, names: r.names };
      } else if (!running) {
        say("The agent stopped before the files were attached");
      } else {
        pastePaths(r.typed);
        term.focus();
        const what = paths.length === 1 ? paths[0].split("/").pop() : `${paths.length} items`;
        const copy = r.folder ? " as a copy; later changes aren't shared" : "";
        say([`Attached ${what}${copy}`, ...r.notes].join(". "), r.folder ? 12_000 : undefined);
      }
    } catch (err) {
      say(`Not attached: ${err}`);
    } finally {
      attaching = false;
    }
  }

  function listed(names: string[]): string {
    const more = names.length - 3;
    return names.slice(0, 3).join(", ") + (more > 0 ? ` and ${more} more` : "");
  }

  function size(bytes: number): string {
    return bytes < 1e6 ? `${Math.max(1, Math.round(bytes / 1e3))} KB` : `${(bytes / 1e6).toFixed(1)} MB`;
  }

  function say(text: string, ms = 6000) {
    if (disposed) return;
    notice = text;
    clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => (notice = null), ms);
  }

  // Every paste arrives here: Cmd+V, Ctrl+Shift+V and the Edit menu. Plain text
  // is xterm's to paste. Copied files may come with their names as text, so
  // then the clipboard itself decides. Without this, an image would reach the
  // agent as an empty paste.
  function onPaste(ev: ClipboardEvent) {
    const text = ev.clipboardData?.getData("text/plain") ?? "";
    const types = ev.clipboardData?.types ?? [];
    if (text && !types.includes("Files") && !types.includes("text/uri-list")) return;
    ev.preventDefault();
    ev.stopImmediatePropagation();
    pasteClipboard(text);
  }

  onMount(() => {
    term = new Terminal({
      cursorBlink: true,
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, "DejaVu Sans Mono", monospace',
      fontSize: 13,
      scrollback: 10_000,
      macOptionIsMeta: true,
      allowProposedApi: false,
      // Links printed by the sandbox (OSC 8 or plain URLs) do nothing on click.
      linkHandler: { activate: () => {} },
      theme: { background: "#121417", foreground: "#d7dad0", cursor: "#d7dad0" },
    });
    fit = new FitAddon();
    term.loadAddon(fit);
    term.open(el);
    fit.fit();

    term.onData((d) => {
      if (!running) {
        if (d.includes("\r")) restart();
        return;
      }
      send(encoder.encode(d));
    });
    term.onBinary((d) => send(Uint8Array.from(d, (c) => c.charCodeAt(0) & 0xff)));
    term.onResize(({ cols, rows }) => {
      if (handle !== null) backend.terminalResize(handle, cols, rows).catch(() => {});
    });
    el.addEventListener("paste", onPaste, true);
    // macOS: Cmd+C / Cmd+V go through the Edit menu, which xterm handles.
    // Elsewhere Ctrl+C belongs to the agent, so copy/paste is Ctrl+Shift+C / V.
    term.attachCustomKeyEventHandler((ev) => {
      if (isShiftEnter(ev)) {
        // Every event type is refused, or xterm sends CR from the keypress.
        ev.preventDefault();
        if (ev.type === "keydown" && running) send(encoder.encode(NEWLINE));
        else if (ev.type === "keydown") restart();
        return false;
      }
      if (isMac || ev.type !== "keydown" || !ev.ctrlKey || !ev.shiftKey) return true;
      if (ev.code === "KeyC") {
        copySelection();
        return false;
      }
      if (ev.code === "KeyV") {
        // Not a key for the agent. The webview then sends a paste event.
        return false;
      }
      return true;
    });

    let pending = false;
    observer = new ResizeObserver(() => {
      if (pending) return;
      pending = true;
      requestAnimationFrame(() => {
        pending = false;
        if (!disposed) fit.fit();
      });
    });
    observer.observe(el);
    term.focus();
    connect();
  });

  onDestroy(() => {
    disposed = true;
    observer?.disconnect();
    clearTimeout(noticeTimer);
    if (handle !== null) backend.terminalDetach(handle).catch(() => {});
    term?.dispose();
  });
</script>

<div class="wrap">
  <div class="bar">
    <span class="dot" class:on={running}></span>
    <span>{status}</span>
    {#if !running && status === "exited"}
      <span class="muted">
        {exitCode === null ? "" : `code ${exitCode} · `}press Enter or
      </span>
      <button onclick={restart}>Restart agent</button>
    {/if}
    {#if ask}
      {@const paths = ask.paths}
      <span class="notice" role="alert">{listed(ask.names)} may hold credentials the agent could read.</span>
      <button onclick={() => attach(paths, true)}>Attach anyway</button>
      <button onclick={() => (ask = null)}>Cancel</button>
    {/if}
    {#if notice}<span class="notice" role="status">{notice}</span>{/if}
    {#if running}
      <button class="attach" onclick={pickFiles} title="Give the agent files. You can also drop or paste them, folders too.">Attach…</button>
    {/if}
    {#if error}<span class="error" title={error}>{error}</span>{/if}
  </div>
  <div class="term" bind:this={el}></div>
</div>

<style>
  .wrap {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 12px;
    font-size: 12px;
    color: var(--term-fg);
    border-bottom: 1px solid #2a2a2a;
  }
  .bar button {
    height: 26px;
    padding: 0 10px;
    font-size: 12px;
    border: 1px solid #444;
    border-radius: 6px;
    background: transparent;
    cursor: pointer;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: #666;
  }
  .dot.on {
    background: #30d158;
  }
  .attach {
    margin-left: auto;
    flex: none;
  }
  .notice {
    opacity: 0.8;
  }
  .muted {
    opacity: 0.7;
  }
  .error {
    color: #ff6961;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .term {
    flex: 1;
    min-height: 0;
    padding: 4px 0 0 6px;
  }
</style>
