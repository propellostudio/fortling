<script lang="ts">
  // Settings → Your files: the user's own files and folders, shared read-only
  // with agents in every repository. Kept per user, never in agent.yaml.
  import { onMount } from "svelte";
  import { backend, type EntryReport, type FilesReport, type SharedFile, type SharedKind } from "./backend";
  import { addPaths, entriesOf, moveEntry, removeEntry, setIncluded, sharedNames } from "./sharedFiles";

  let files = $state.raw<SharedFile[]>([]);
  let saved = $state.raw<SharedFile[]>([]);
  let report = $state.raw<FilesReport>({ entries: [] });
  let loaded = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let justSaved = $state(false);
  let typed = $state("");
  let typedKind = $state<SharedKind>("reference");
  /** The latest check; replies to earlier ones are ignored. */
  let latest = 0;

  let dirty = $derived(JSON.stringify(files) !== JSON.stringify(saved));

  onMount(async () => {
    try {
      report = await backend.filesList();
      files = saved = entriesOf(report);
      loaded = true;
    } catch (e) {
      error = String(e);
    }
  });

  /** Show what a changed list would share. Nothing is saved yet. */
  async function change(next: SharedFile[]) {
    const before = files;
    const mine = ++latest;
    files = next;
    busy = true;
    justSaved = false;
    try {
      const r = await backend.filesCheck(next);
      if (mine !== latest) return;
      report = r;
      files = entriesOf(r);
      error = null;
    } catch (e) {
      if (mine !== latest) return;
      files = before;
      error = String(e);
    }
    busy = false;
  }

  async function pick(kind: SharedKind, folder: boolean) {
    const paths = await backend.pickShared(folder);
    if (paths.length) await change(addPaths(files, paths, kind));
  }

  async function addTyped(e: SubmitEvent) {
    e.preventDefault();
    const path = typed;
    typed = "";
    await change(addPaths(files, [path], typedKind));
  }

  async function save() {
    busy = true;
    try {
      report = await backend.filesSave(files);
      files = saved = entriesOf(report);
      error = null;
      justSaved = true;
    } catch (e) {
      error = String(e);
    }
    busy = false;
  }

  function found(path: string): EntryReport | undefined {
    return report.entries.find((e) => e.path === path);
  }
</script>

<p class="lede">
  Instructions and reference files of your own, for agents in every project. They are copied, read-only, at each Start.
</p>

<p class="warn">
  The agent can read everything in the files and folders you add, including files you add to them later, and can send it
  to its model provider or any allowed host. Secret detection will miss some things.
</p>

<div class="line">
  <button class="btn" onclick={() => pick("instructions", false)} disabled={!loaded}>Add instructions…</button>
  <button class="btn" onclick={() => pick("reference", false)} disabled={!loaded}>Add files…</button>
  <button class="btn" onclick={() => pick("reference", true)} disabled={!loaded}>Add folder…</button>
</div>

<form class="line" onsubmit={addTyped}>
  <label class="visually-hidden" for="shared-path">Path</label>
  <input id="shared-path" class="mono" placeholder="or type a path, e.g. ~/.claude/CLAUDE.md" bind:value={typed} />
  <label class="visually-hidden" for="shared-kind">Use as</label>
  <select id="shared-kind" bind:value={typedKind}>
    <option value="reference">Reference</option>
    <option value="instructions">Instructions</option>
  </select>
  <button class="btn" type="submit" disabled={!loaded || !typed.trim()}>Add</button>
</form>

{#if error}<p class="error">{error}</p>{/if}

{#if loaded && !files.length}
  <p class="muted">Nothing is shared.</p>
{/if}

<ul>
  {#each files as f, i (f.path)}
    {@const entry = found(f.path)}
    <li>
      <div class="line">
        <code class="path">{f.path}</code>
        <span class="muted small">{f.kind === "instructions" ? "instructions" : "reference"}</span>
        <button class="linkbtn" onclick={() => change(moveEntry(files, i, -1))} disabled={i === 0} aria-label="Move {f.path} up">Up</button>
        <button class="linkbtn" onclick={() => change(moveEntry(files, i, 1))} disabled={i === files.length - 1} aria-label="Move {f.path} down">Down</button>
        <button class="linkbtn" onclick={() => change(removeEntry(files, i))} aria-label="Remove {f.path}">Remove</button>
      </div>
      {#if entry?.error}
        <p class="error small">Not shared: {entry.error}</p>
      {:else if entry}
        {#each entry.files.filter((x) => x.flagged) as x (x.path)}
          <label class="flagged small">
            <input
              type="checkbox"
              checked={x.shared}
              onchange={(e) => change(setIncluded(files, i, x.path, e.currentTarget.checked))}
            />
            Include <code>{x.path || "this"}</code> anyway: {x.flagged}
          </label>
        {/each}
        {@const names = sharedNames(entry)}
        {#if f.kind === "reference" && (names.length || entry.notes.length)}
          <details class="small">
            <summary>{names.length} file{names.length === 1 ? "" : "s"} to be shared</summary>
            {#each names as n}<div><code>{n}</code></div>{/each}
            {#each entry.notes as note}<div class="muted">{note}</div>{/each}
          </details>
        {/if}
      {/if}
    </li>
  {/each}
</ul>

<div class="line">
  <button class="btn large" onclick={() => change(saved)} disabled={!dirty || busy}>Discard</button>
  <button class="btn large primary" onclick={save} disabled={!dirty || busy}>{busy ? "Checking…" : "Save"}</button>
  {#if justSaved}<span class="muted small" role="status">Saved. Applies at the next Start.</span>{/if}
</div>

<style>
  .line {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin: 12px 0;
    max-width: 760px;
  }
  .line input {
    flex: 1;
    min-width: 200px;
  }
  .warn {
    color: var(--warn);
    max-width: 720px;
  }
  ul {
    list-style: none;
    padding: 0;
    max-width: 760px;
  }
  li {
    padding: 8px 0;
    border-bottom: 1px solid var(--border-soft);
  }
  li .line {
    margin: 0;
  }
  .path {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .small {
    font-size: 12.5px;
  }
  .flagged {
    display: flex;
    align-items: baseline;
    gap: 6px;
    margin-top: 6px;
  }
  details {
    margin-top: 6px;
  }
</style>
