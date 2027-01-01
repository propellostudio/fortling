<script lang="ts">
  // Settings (M7), as a full view: a form generated from agent.yaml's JSON
  // Schema, for the base file or one profile, one section at a time. Each field
  // shows what the resolved spec has and which layer set it. Saving shows the
  // agent.yaml diff first; the write keeps the file's comments and happens only
  // if the file is unchanged since. With `draft` it edits a new agent.yaml that
  // is not written yet (Customize): the edits go back to the create dialog,
  // which shows the whole file, so there is no diff step.
  import { backend, type DiffLine, type FieldOrigin, type GithubStatus, type Layer, type SettingsView } from "./backend";
  import {
    buildFields,
    collectChanges,
    initialDraft,
    keyOf,
    signInSecrets,
    type Draft,
    type Field,
    type FieldChange,
    type Json,
  } from "./settingsForm";
  import GitHubSettings from "./GitHubSettings.svelte";
  import SharedFiles from "./SharedFiles.svelte";
  import { githubView } from "./githubState";

  let {
    repo,
    name,
    profile,
    draft: newFile,
    onSaved = () => {},
    onRestart,
    onBack,
    onSignIn,
    onGithub,
    github = null,
    onGithubRepository,
    onGithubDisconnect,
    signInKey = "",
    open = null,
  }: {
    repo: string;
    name: string;
    profile: string | null;
    draft?: { text: string; apply: (changes: FieldChange[]) => Promise<void> };
    onSaved?: () => void;
    /** Stops and starts the project's sandbox, if it is running. */
    onRestart?: () => void;
    onBack: () => void;
    /** Opens Connect, where the agent sign-in is changed. */
    onSignIn?: () => void;
    /** Opens Connect GitHub for the repository agent.yaml names. */
    onGithub?: () => void;
    /** The connection for the repository agent.yaml names. */
    github?: GithubStatus | null;
    /** agent.yaml's GitHub repository was just set (or removed). */
    onGithubRepository?: (repository: string | null) => void;
    onGithubDisconnect?: () => void;
    /** Changes when the sign-in does: the resolved view is read again (drafts stay). */
    signInKey?: string;
    /** A section to show; a new object jumps there again. */
    open?: { section: string } | null;
  } = $props();

  let view = $state<SettingsView | null>(null);
  let error = $state<string | null>(null);
  /** null: the base file; otherwise a profile name. */
  let scope = $state<string | null>(null);
  let newProfile = $state("");
  let drafts = $state<Record<string, Draft>>({});
  let removed = $state<Set<string>>(new Set());
  let extra = $state<Record<string, string[]>>({});
  let newNames = $state<Record<string, string>>({});
  let newItems = $state<Record<string, string>>({});
  let review = $state<{ changes: FieldChange[]; diff: DiffLine[] } | null>(null);
  let saving = $state(false);
  /** The section shown: a top-level field's key, "general", "yours" or "resolved". */
  let section = $state("network");
  $effect(() => {
    if (open) section = open.section;
  });

  /** Names for keys that don't read well; the key is shown under the name. */
  const names: Record<string, string> = {
    "/preset": "Security preset",
    "/agent/name": "Agent",
    "/agent/command": "Command",
    "/agent/version": "Version",
    "/agent/env": "Environment variables",
    "/network/egress/default": "Other hosts",
    "/network/egress/privateNetworks": "Private network addresses",
    "/network/egress/allow": "Allowed hosts",
    "/workspace/mount": "Project folder",
    "/workspace/readonly": "Extra read-only folders",
    "/workspace/protected": "Protected paths",
    "/runtime/driver": "Driver",
    "/runtime/isolation": "Isolation",
    "/runtime/image": "Image",
    "/runtime/resources/cpus": "CPUs",
    "/runtime/resources/memory": "Memory",
    "/runtime/resources/timeout": "Stops after",
    "/preview/ports": "Ports",
    "/preview/rewriteHost": "Rewrite the Host header",
  };
  /** Secrets the user's sign-in adds: shown in Secrets, read-only, never saved. */
  let signIn = $derived(signInSecrets(view?.resolved ?? null));

  /** The project's github.com `origin` remote. */
  let origin = $state<string | null>(null);
  $effect(() => {
    const r = repo;
    origin = null;
    backend
      .githubOrigin(r)
      .then((o) => {
        if (repo === r) origin = o;
      })
      .catch(() => {});
  });
  let githubRepository = $derived(
    (view?.resolved?.value as { github?: { repository?: string } } | undefined)?.github?.repository ?? null,
  );

  // Written at once: the button is the decision, and more access still asks
  // for approval.
  async function setRepository(repository: string | null) {
    if (!view) return;
    saving = true;
    try {
      await backend.settingsSave(repo, view.text, [{ path: ["github", "repository"], value: repository }]);
      await load();
      onGithubRepository?.(repository);
    } catch (e) {
      error = String(e);
    } finally {
      saving = false;
    }
  }

  // Top-level agent.yaml keys, as the sections are called.
  const titles: Record<string, string> = {
    agent: "Agent",
    runtime: "Machine",
    workspace: "Project files",
    network: "Network",
    secrets: "Secrets",
    preview: "Previews",
    github: "GitHub",
  };
  const order = ["agent", "network", "workspace", "secrets", "github", "runtime", "preview"];

  async function load() {
    try {
      // The resolved view follows the scope being edited.
      const p = scope ?? profile;
      view = newFile ? await backend.settingsDraft(newFile.text, p) : await backend.settingsLoad(repo, p);
      error = view.problem;
    } catch (e) {
      error = String(e);
      view = null;
    }
  }

  function reset() {
    drafts = {};
    removed = new Set();
    extra = {};
    review = null;
  }

  $effect(() => {
    void repo;
    void scope;
    void signInKey;
    load();
  });

  let profiles = $derived(
    Object.keys(((view?.file?.profiles as Record<string, unknown> | undefined) ?? {}) as object),
  );
  let fields = $derived(view?.file ? buildFields(view.schema, view.file as Json, scope, extra) : []);
  let pending = $derived(collectChanges(fields, drafts, removed));
  let scopeRemoved = $derived(scope !== null && removed.has(keyOf(["profiles", scope])));
  let sections = $derived(
    fields
      .filter((f) => f.kind === "group" || f.kind === "dict")
      .sort((a, b) => rank(a) - rank(b)),
  );
  let general = $derived(fields.filter((f) => f.kind !== "group" && f.kind !== "dict"));
  let current = $derived(sections.find((f) => topKey(f) === section) ?? null);
  let count = $derived(changesToSend().length);

  function topKey(f: Field): string {
    return f.path[scope === null ? 0 : 2];
  }
  function rank(f: Field): number {
    const i = order.indexOf(topKey(f));
    return i < 0 ? order.length : i;
  }
  function title(key: string): string {
    return titles[key] ?? key.charAt(0).toUpperCase() + key.slice(1);
  }

  function choices(f: Field): string[] {
    return f.kind === "bool" ? ["true", "false"] : (f.options ?? []);
  }

  function draft(f: Field): Draft {
    return drafts[f.key] ?? initialDraft(f);
  }
  function edit(f: Field, text: string) {
    drafts[f.key] = { text, unset: false };
    review = null;
  }
  function usePreset(f: Field) {
    drafts[f.key] = { text: "", unset: true };
    review = null;
  }
  function changed(f: Field): boolean {
    const d = drafts[f.key];
    if (!d) return false;
    const i = initialDraft(f);
    return d.unset !== i.unset || (!d.unset && d.text !== i.text);
  }

  // What the resolved spec has for a field, and which layer set it.
  function resolved(f: Field): { value: string; origin: FieldOrigin | undefined } | null {
    const r = view?.resolved;
    if (!r) return null;
    let v: unknown = r.value;
    for (const seg of f.ptr.split("/").slice(1)) {
      const k = seg.replaceAll("~1", "/").replaceAll("~0", "~");
      v = (v as Record<string, unknown> | undefined)?.[k];
    }
    if (v === undefined) return null;
    let origin: FieldOrigin | undefined = r.origins[f.ptr];
    if (!origin) {
      // A list or map: the layer of its first entry.
      const sub = Object.keys(r.origins).find((p) => p.startsWith(f.ptr + "/"));
      origin = sub ? r.origins[sub] : undefined;
    }
    const value = typeof v === "string" ? v : Array.isArray(v) ? v.join(", ") : JSON.stringify(v);
    return { value, origin };
  }
  function layerName(l: Layer): string {
    switch (l.kind) {
      case "preset":
        return `the preset (${l.name})`;
      case "file":
        return "agent.yaml";
      case "profile":
        return `profile ${l.name}`;
      case "user":
        return "your sign-in";
      default:
        return "the default";
    }
  }
  function originText(o: FieldOrigin | undefined): string {
    if (!o) return "";
    if (o.history && o.history.length > 1) return o.history.map(([l, op]) => `${layerName(l)} ${op}`).join(" → ");
    return layerName(o.layer) + (o.op && o.op !== "replace" ? ` (${o.op})` : "");
  }

  // Lists are edited as rows; the draft keeps them one per line.
  function items(f: Field): string[] {
    const d = draft(f);
    return d.unset ? [] : d.text.split("\n").filter((s) => s.trim() !== "");
  }
  function removeItem(f: Field, i: number) {
    const next = items(f).filter((_, j) => j !== i);
    if (next.length === 0 && initialDraft(f).unset) usePreset(f);
    else edit(f, next.join("\n"));
  }
  function addItem(f: Field, e?: SubmitEvent) {
    e?.preventDefault();
    const v = (newItems[f.key] ?? "").trim();
    if (!v) return;
    edit(f, [...items(f), v].join("\n"));
    newItems[f.key] = "";
  }

  function addEntry(f: Field) {
    const n = (newNames[f.key] ?? "").trim();
    if (!n) return;
    extra[f.key] = [...(extra[f.key] ?? []), n];
    newNames[f.key] = "";
  }
  function toggleRemove(key: string) {
    const s = new Set(removed);
    if (s.has(key)) s.delete(key);
    else s.add(key);
    removed = s;
    review = null;
  }

  function submitProfile(e: SubmitEvent) {
    e.preventDefault();
    addProfile();
  }

  function addProfile() {
    const n = newProfile.trim();
    if (!/^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(n)) {
      error = "Profile names are lowercase letters, digits and dashes.";
      return;
    }
    newProfile = "";
    error = null;
    reset();
    scope = n;
  }

  function changesToSend(): FieldChange[] {
    if (scopeRemoved && scope !== null) return [{ path: ["profiles", scope], value: null }];
    return pending.changes;
  }

  async function showReview() {
    if (!view) return;
    try {
      const changes = changesToSend();
      const r = await backend.settingsPreview(view.text, changes);
      review = { changes, diff: r.diff };
      error = null;
    } catch (e) {
      error = String(e);
    }
  }

  async function applyDraft() {
    if (!newFile) return;
    saving = true;
    try {
      await newFile.apply(changesToSend());
    } catch (e) {
      error = e instanceof Error ? e.message : String(e);
    } finally {
      saving = false;
    }
  }

  async function save() {
    if (!view || !review) return;
    saving = true;
    try {
      await backend.settingsSave(repo, view.text, review.changes);
      if (scopeRemoved) scope = null;
      reset();
      await load();
      onSaved();
    } catch (e) {
      error = String(e);
    } finally {
      saving = false;
    }
  }

  // The resolved spec's leaves, for the "Resolved spec" section.
  let rows = $derived(
    view?.resolved
      ? Object.entries(view.resolved.origins)
          .filter(([ptr]) => !/\/\d+$/.test(ptr))
          .sort(([a], [b]) => a.localeCompare(b))
      : [],
  );
  function resolvedAt(ptr: string): string {
    let v: unknown = view?.resolved?.value;
    for (const seg of ptr.split("/").slice(1)) {
      v = (v as Record<string, unknown> | undefined)?.[seg.replaceAll("~1", "/").replaceAll("~0", "~")];
    }
    return typeof v === "string" ? v : JSON.stringify(v);
  }
</script>

{#snippet leaf(f: Field)}
  {@const d = draft(f)}
  {@const r = resolved(f)}
  <div class="field" class:changed={changed(f)}>
    <div class="label">
      <label for={f.key}>{names[f.ptr] ?? f.label}{changed(f) ? " •" : ""}</label>
      {#if names[f.ptr]}<span class="key mono">{f.path.slice(scope === null ? 0 : 2).join(".")}</span>{/if}
      {#if f.description}<span class="desc">{f.description}</span>{/if}
    </div>
    <div class="input">
      {#if f.kind === "list"}
        <ul class="rows">
          {#each items(f) as item, i}
            <li>
              <span class="mono">{item}</span>
              <button class="iconbtn" aria-label="Remove {item}" onclick={() => removeItem(f, i)}>
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"></path></svg>
              </button>
            </li>
          {/each}
          <li class="add-row">
            <form onsubmit={(e) => addItem(f, e)}>
              <label class="visually-hidden" for="{f.key}-new">Add to {f.label}</label>
              <input id="{f.key}-new" class="mono" placeholder={f.examples?.[0] ? `e.g. ${f.examples[0]}` : "Add"} bind:value={newItems[f.key]} />
              <button class="btn small" type="submit">Add</button>
            </form>
          </li>
        </ul>
      {:else if f.kind === "enum" || f.kind === "bool"}
        <select id={f.key} value={d.unset ? "" : d.text} onchange={(e) => (e.currentTarget.value === "" ? usePreset(f) : edit(f, e.currentTarget.value))}>
          <option value="">{r ? `Follow ${originText(r.origin) || "the preset"}: ${r.value}` : "Not set"}</option>
          {#each choices(f) as o}
            <option value={o}>{o}</option>
          {/each}
        </select>
      {:else if f.kind === "map"}
        <textarea
          id={f.key}
          class="mono"
          rows={Math.min(6, Math.max(2, d.text.split("\n").length + 1))}
          placeholder="NAME=value, one per line"
          value={d.text}
          oninput={(e) => edit(f, e.currentTarget.value)}
        ></textarea>
      {:else}
        <input
          id={f.key}
          class="mono"
          list={f.examples ? `${f.key}-examples` : undefined}
          placeholder={d.unset && r ? r.value : ""}
          value={d.text}
          oninput={(e) => edit(f, e.currentTarget.value)}
        />
        {#if f.examples}
          <datalist id={`${f.key}-examples`}>
            {#each f.examples as x}<option value={x}></option>{/each}
          </datalist>
        {/if}
      {/if}
      {#if pending.errors[f.key]}<span class="error small">Expected {pending.errors[f.key]}</span>{/if}
      <span class="origin">
        {#if d.unset}
          {#if r}Following {originText(r.origin) || "the default"}{f.kind === "list" && r.value ? `: ${r.value}` : ""}{/if}
        {:else}
          {changed(f) ? "Edited, not saved" : `Set in ${originText(r?.origin) || "agent.yaml"}`}
          · <button class="linkbtn" onclick={() => usePreset(f)}>Use the preset</button>
        {/if}
      </span>
    </div>
  </div>
{/snippet}

{#snippet node(f: Field, top: boolean)}
  {#if f.kind === "group"}
    {#if top}
      {#each f.children ?? [] as c (c.key)}{@render node(c, false)}{/each}
    {:else}
      <fieldset class:removed={removed.has(f.key)}>
        <legend>
          {f.label}
          {#if f.removable}
            <button class="linkbtn" onclick={() => toggleRemove(f.key)}>{removed.has(f.key) ? "Keep" : "Remove"}</button>
          {/if}
        </legend>
        {#if !removed.has(f.key)}
          {#each f.children ?? [] as c (c.key)}{@render node(c, false)}{/each}
        {/if}
      </fieldset>
    {/if}
  {:else if f.kind === "dict"}
    <fieldset>
      {#if !top}<legend>{f.label}</legend>{/if}
      {#if f.ptr === "/secrets"}
        {#each signIn as s (s.name)}
          <div class="field signin" aria-label="{s.name}, from your sign-in, read-only">
            <div class="label">
              <code>{s.name}</code>
              <span class="badge">From your sign-in</span>
            </div>
            <p class="origin">
              Sent only to {s.hosts.join(", ") || "no host"}. Your credential, not the project's, so it isn't saved
              in agent.yaml{#if s.from.startsWith("keychain://fortling/github/")}{#if onGithub} · <button class="linkbtn" onclick={onGithub}>Change GitHub connection</button>{/if}{:else if onSignIn} · <button class="linkbtn" onclick={onSignIn}>Change sign-in</button>{/if}
            </p>
          </div>
        {/each}
      {/if}
      {#each f.children ?? [] as c (c.key)}{@render node(c, false)}{/each}
      <div class="add">
        <input class="mono" placeholder="NEW_NAME" bind:value={newNames[f.key]} />
        <button class="btn small" onclick={() => addEntry(f)}>Add</button>
      </div>
    </fieldset>
  {:else}
    {@render leaf(f)}
  {/if}
{/snippet}

<div class="settings">
  <div class="top">
    <button class="btn quiet back" onclick={onBack}>
      <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M15 6l-6 6 6 6"></path></svg>
      {name}
    </button>
    <h1>{newFile ? "Customize the new agent.yaml" : "Settings"}</h1>
    <span class="spacer"></span>
    {#if section !== "yours" || newFile}
    <label class="scope muted">
      Editing
      <select
        value={scope ?? ""}
        onchange={(e) => {
          reset();
          scope = e.currentTarget.value === "" ? null : e.currentTarget.value;
        }}
      >
        <option value="">agent.yaml (all profiles)</option>
        {#each profiles as p}<option value={p}>Profile: {p}</option>{/each}
        {#if scope !== null && !profiles.includes(scope)}<option value={scope}>Profile: {scope} (new)</option>{/if}
      </select>
    </label>
    <form class="newprofile" onsubmit={submitProfile}>
      <label class="visually-hidden" for="new-profile">New profile name</label>
      <input id="new-profile" placeholder="New profile" bind:value={newProfile} />
    </form>
    {#if scope !== null && profiles.includes(scope)}
      <button class="linkbtn" onclick={() => toggleRemove(keyOf(["profiles", scope!]))}>
        {scopeRemoved ? "Keep this profile" : "Remove this profile"}
      </button>
    {/if}
    {/if}
  </div>

  <div class="body">
    <nav aria-label="Sections">
      {#if !newFile}<span class="group muted">This project</span>{/if}
      {#if general.length}
        <button class:on={section === "general"} aria-current={section === "general" ? "page" : undefined} onclick={() => (section = "general")}>General</button>
      {/if}
      {#each sections as f (f.key)}
        <button class:on={section === topKey(f)} aria-current={section === topKey(f) ? "page" : undefined} onclick={() => (section = topKey(f))}>{title(topKey(f))}</button>
      {/each}
      <button class:on={section === "resolved"} onclick={() => (section = "resolved")}>Resolved spec</button>
      {#if !newFile}
        <span class="group muted">All projects</span>
        <button class:on={section === "yours"} aria-current={section === "yours" ? "page" : undefined} onclick={() => (section = "yours")}>Personal files</button>
      {/if}
    </nav>

    <main>
      {#if error}<p class="error">{error}</p>{/if}
      {#if section === "yours" && !newFile}
        <h2>Personal files</h2>
        <SharedFiles {onRestart} />
      {:else if scopeRemoved}
        <p class="muted">Profile {scope} will be removed from agent.yaml.</p>
      {:else if section === "resolved"}
        <h2>Resolved spec</h2>
        <p class="lede">Every value the sandbox gets{view?.resolved ? `, with preset ${view.resolved.preset}` : ""}, and which layer set it.</p>
        {#each view?.resolved?.warnings ?? [] as w}<p class="warn">{w}</p>{/each}
        <table>
          <thead><tr><th>Field</th><th>Value</th><th>Set by</th></tr></thead>
          <tbody>
            {#each rows as [ptr, origin]}
              <tr><td><code>{ptr}</code></td><td><code>{resolvedAt(ptr)}</code></td><td>{originText(origin)}</td></tr>
            {/each}
          </tbody>
        </table>
      {:else if section === "general"}
        <h2>General</h2>
        {#each general as f (f.key)}{@render leaf(f)}{/each}
      {:else if section === "github" && current && !newFile && scope === null}
        <h2>GitHub</h2>
        <GitHubSettings
          view={githubView(githubRepository, origin, github)}
          busy={saving}
          onUse={setRepository}
          onToken={() => onGithub?.()}
          onDisconnect={() => onGithubDisconnect?.()}
          onRemove={() => setRepository(null)}
        />
      {:else if current}
        <h2>{title(section)}</h2>
        {#if current.description}<p class="lede">{current.description}</p>{/if}
        <div class="fields">{@render node(current, true)}</div>
      {:else if view?.file}
        <p class="muted">Choose a section.</p>
      {/if}
    </main>
  </div>

  <!-- Personal files are saved on their own; agent.yaml's bar shows only with edits to save. -->
  <div class="savebar" hidden={section === "yours" && !newFile && count === 0}>
    <span class="muted">
      {count
        ? `${count} unsaved change${count === 1 ? "" : "s"}. ${newFile ? "Nothing is written until you create the file." : "Saving applies to a running agent, else at the next Start; more access asks for your approval first."}`
        : newFile
          ? "No changes yet."
          : "No unsaved changes."}
    </span>
    <button class="btn large" disabled={count === 0 && Object.keys(drafts).length === 0} onclick={reset}>Discard</button>
    <button
      class="btn large primary"
      disabled={saving || !view?.file || count === 0 || Object.keys(pending.errors).length > 0}
      onclick={newFile ? applyDraft : showReview}
    >
      {newFile ? "Use these changes" : "Review and save"}
    </button>
  </div>
</div>

{#if review}
  <div class="scrim">
    <div class="sheet diffsheet" role="dialog" aria-modal="true" aria-labelledby="diff-title">
      <div class="sheet-head">
        <h1 id="diff-title">Save agent.yaml</h1>
        <p>The file will change like this. Its comments and layout are kept.</p>
      </div>
      <div class="sheet-body">
        <pre class="diff">{#each review.diff as l}<span class:plus={l.op === "+"} class:minus={l.op === "-"} class:gap={l.op === "…"}>{l.op === "…" ? "…" : `${l.op} ${l.text}`}
</span>{/each}</pre>
      </div>
      <div class="sheet-foot">
        <button class="btn large" onclick={() => (review = null)} disabled={saving}>Back</button>
        <button class="btn large primary" onclick={save} disabled={saving}>{saving ? "Saving…" : "Save"}</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .settings {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .top {
    flex: none;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--surface);
    flex-wrap: wrap;
  }
  .back {
    padding: 0 10px;
    color: var(--accent);
  }
  .top h1 {
    margin: 0;
    font-size: 15px;
    font-weight: 600;
  }
  .spacer {
    flex: 1;
  }
  .scope {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
  }
  .scope select {
    color: var(--fg);
  }
  .newprofile input {
    width: 140px;
  }
  .body {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  nav {
    flex: 0 0 184px;
    padding: 12px 8px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    border-right: 1px solid var(--border);
    background: var(--surface);
  }
  .group {
    padding: 10px 10px 4px;
    font-size: 11.5px;
  }
  nav button {
    padding: 7px 10px;
    border: 0;
    border-radius: 6px;
    font-size: 13px;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  nav button:hover {
    background: var(--sunken);
  }
  nav button.on {
    font-weight: 600;
    color: var(--accent-hover);
    background: var(--accent-soft);
  }
  main {
    flex: 1;
    min-width: 0;
    overflow: auto;
    padding: 28px 40px;
  }
  main h2 {
    margin: 0 0 6px;
    font-size: 18px;
    font-weight: 600;
  }
  main .lede {
    max-width: 720px;
    margin-bottom: 20px;
  }
  .fields {
    max-width: 760px;
  }
  .field {
    display: grid;
    grid-template-columns: minmax(140px, 220px) minmax(0, 1fr);
    gap: 20px;
    padding: 14px 0;
    border-bottom: 1px solid var(--border-soft);
    max-width: 760px;
  }
  .label {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .label label {
    font-weight: 500;
  }
  .field.changed .label label {
    color: var(--accent);
  }
  .key {
    font-size: 11.5px;
    color: var(--muted);
  }
  .desc {
    font-size: 12.5px;
    line-height: 1.4;
    color: var(--muted);
  }
  .input {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .origin {
    font-size: 12px;
    color: var(--muted);
  }
  .origin .linkbtn {
    font-size: 12px;
  }
  .rows {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--surface);
    overflow: hidden;
  }
  .rows li {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 6px 8px 6px 14px;
    border-bottom: 1px solid var(--border-soft);
  }
  .rows li .mono {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .rows .add-row {
    border-bottom: 0;
    padding: 8px;
  }
  .add-row form {
    flex: 1;
    display: flex;
    gap: 8px;
  }
  .add-row input {
    flex: 1;
  }
  fieldset {
    margin: 12px 0;
    padding: 4px 16px 8px;
    border: 1px solid var(--border);
    border-radius: 10px;
  }
  .signin .label {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .badge {
    font-size: 11px;
    padding: 1px 8px;
    border-radius: 999px;
    color: var(--accent-hover);
    background: var(--accent-soft);
  }
  fieldset.removed {
    opacity: 0.5;
  }
  legend {
    padding: 0 6px;
    font-weight: 600;
  }
  .add {
    display: flex;
    gap: 8px;
    margin-top: 10px;
  }
  .small {
    font-size: 12px;
  }
  .warn {
    color: var(--warn);
  }
  table {
    border-collapse: collapse;
    width: 100%;
    font-size: 12.5px;
  }
  th,
  td {
    text-align: left;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border-soft);
    vertical-align: top;
  }
  th {
    color: var(--muted);
    font-weight: 500;
  }
  td code {
    overflow-wrap: anywhere;
  }
  .savebar {
    flex: none;
    height: 52px;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 0 12px;
    border-top: 1px solid var(--border);
    background: var(--surface);
  }
  .savebar[hidden] {
    display: none;
  }
  .savebar .muted {
    flex: 1;
    font-size: 13px;
  }
  .diffsheet {
    max-width: 760px;
  }
  .diff {
    margin: 0;
    padding: 10px;
    border-radius: 8px;
    background: var(--sunken);
    overflow: auto;
  }
  .diff .plus {
    color: var(--ok);
  }
  .diff .minus {
    color: var(--danger);
  }
  .diff .gap {
    color: var(--muted);
  }
</style>
