<script lang="ts">
  // Settings → Personal files: the user's own instruction and reference files,
  // shared read-only with agents in every project. Kept per user, never in
  // agent.yaml.
  import { onMount } from "svelte";
  import { backend, type EntryReport, type FilesReport, type SharedFile, type SharedKind } from "./backend";
  import { addPaths, entriesOf, moveEntry, neighbour, removeEntry, setIncluded, sharedNames } from "./sharedFiles";

  let {
    onRestart,
  }: {
    /** Stops and starts this project's sandbox; given while it is running. */
    onRestart?: () => void;
  } = $props();

  let files = $state.raw<SharedFile[]>([]);
  let saved = $state.raw<SharedFile[]>([]);
  let report = $state.raw<FilesReport>({ entries: [] });
  let loaded = $state(false);
  /** Why the list could not be read; nothing can be changed then. */
  let unavailable = $state<string | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let justSaved = $state(false);
  let typed = $state("");
  let typedKind = $state<SharedKind>("reference");
  /** The latest check; replies to earlier ones are ignored. */
  let latest = 0;

  let dirty = $derived(JSON.stringify(files) !== JSON.stringify(saved));

  const groups: { kind: SharedKind; title: string; about: string }[] = [
    {
      kind: "instructions",
      title: "Instructions",
      about: "The agent reads these at the start, in this order. Text files such as your CLAUDE.md or AGENTS.md.",
    },
    { kind: "reference", title: "Reference files", about: "The agent can open these when it needs them." },
  ];

  async function load() {
    unavailable = null;
    try {
      report = await backend.filesList();
      files = saved = entriesOf(report);
      loaded = true;
    } catch (e) {
      // An older fortling daemon, still running, has no such request.
      unavailable = String(e).includes("404 Not Found")
        ? "The fortling daemon that is running is older than this app. Run `fortling daemon restart` (it ends running agents' terminals), then try again."
        : String(e);
    }
  }
  onMount(load);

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
  Your own files, for the agent in every project on this computer. They are not part of agent.yaml. The agent gets a
  read-only copy at each Start.
</p>

{#if unavailable}
  <p class="error">{unavailable}</p>
  <button class="btn" onclick={load}>Try again</button>
{:else if !loaded}
  <p class="muted">Loading…</p>
{:else}
  <p class="warn">
    The agent can read everything in the files and folders you add, including files you add to them later, and can send
    it to its model provider or any allowed host. Secret detection will miss some things.
  </p>

  {#each groups as group (group.kind)}
    <section aria-label={group.title}>
      <h3>{group.title}</h3>
      <p class="muted small">{group.about}</p>
      <ul>
        {#each files as f, i (f.path)}
          {#if f.kind === group.kind}
            {@const entry = found(f.path)}
            <li>
              <div class="line">
                <code class="path">{f.path}</code>
                {#if f.kind === "instructions"}
                  <button class="linkbtn" onclick={() => change(moveEntry(files, i, -1))} disabled={neighbour(files, i, -1) === null} aria-label="Move {f.path} up">Up</button>
                  <button class="linkbtn" onclick={() => change(moveEntry(files, i, 1))} disabled={neighbour(files, i, 1) === null} aria-label="Move {f.path} down">Down</button>
                {/if}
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
          {/if}
        {/each}
      </ul>
      <div class="line">
        {#if group.kind === "instructions"}
          <button class="btn" onclick={() => pick("instructions", false)}>Add instruction file…</button>
        {:else}
          <button class="btn" onclick={() => pick("reference", false)}>Add files…</button>
          <button class="btn" onclick={() => pick("reference", true)}>Add folder…</button>
        {/if}
      </div>
    </section>
  {/each}

  <details class="bypath">
    <summary>Add by path (for hidden folders, such as ~/.claude)</summary>
    <form class="line" onsubmit={addTyped}>
      <label class="visually-hidden" for="shared-path">Path</label>
      <input id="shared-path" class="mono" placeholder="~/.claude/CLAUDE.md" bind:value={typed} />
      <label class="visually-hidden" for="shared-kind">Add as</label>
      <select id="shared-kind" bind:value={typedKind}>
        <option value="reference">Reference file</option>
        <option value="instructions">Instructions</option>
      </select>
      <button class="btn" type="submit" disabled={!typed.trim()}>Add</button>
    </form>
  </details>

  {#if error}<p class="error">{error}</p>{/if}

  {#if dirty}
    <div class="line">
      <button class="btn large" onclick={() => change(saved)} disabled={busy}>Discard</button>
      <button class="btn large primary" onclick={save} disabled={busy}>{busy ? "Checking…" : "Save"}</button>
      <span class="muted small">Not saved yet.</span>
    </div>
  {:else if justSaved}
    <div class="line">
      <span class="muted small" role="status">Saved. Stop and Start a running project to apply it.</span>
      {#if onRestart}
        <button class="btn" onclick={onRestart}>Restart now</button>
        <span class="muted small">Restarts this project's sandbox and agent.</span>
      {/if}
    </div>
  {/if}
{/if}

<style>
  section {
    margin-top: 20px;
    max-width: 760px;
  }
  h3 {
    margin: 0 0 2px;
    font-size: 14px;
    font-weight: 600;
  }
  section p {
    margin: 0;
  }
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
    margin: 6px 0 0;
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
  .bypath {
    margin-top: 20px;
  }
</style>
