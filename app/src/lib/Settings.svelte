<script lang="ts">
  // Settings (M7): a form generated from agent.yaml's JSON Schema, for the base
  // file or one profile. Each field shows what the resolved spec has and which
  // layer set it. Saving shows the agent.yaml diff first; the write keeps the
  // file's comments and happens only if the file is unchanged since.
  import { backend, layerLabel, type DiffLine, type FieldOrigin, type SettingsView } from "./backend";
  import {
    buildFields,
    collectChanges,
    initialDraft,
    keyOf,
    type Draft,
    type Field,
    type FieldChange,
    type Json,
  } from "./settingsForm";

  let { repo, profile, onSaved }: { repo: string; profile: string | null; onSaved: () => void } = $props();

  let view = $state<SettingsView | null>(null);
  let error = $state<string | null>(null);
  /** null: the base file; otherwise a profile name. */
  let scope = $state<string | null>(null);
  let newProfile = $state("");
  let drafts = $state<Record<string, Draft>>({});
  let removed = $state<Set<string>>(new Set());
  let extra = $state<Record<string, string[]>>({});
  let newNames = $state<Record<string, string>>({});
  let review = $state<{ changes: FieldChange[]; diff: DiffLine[] } | null>(null);
  let saving = $state(false);

  async function load() {
    try {
      // The resolved view follows the scope being edited.
      view = await backend.settingsLoad(repo, scope ?? profile);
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
    load();
  });

  let profiles = $derived(
    Object.keys(((view?.file?.profiles as Record<string, unknown> | undefined) ?? {}) as object),
  );
  let fields = $derived(
    view?.file ? buildFields(view.schema, view.file as Json, scope, extra) : [],
  );
  let pending = $derived(collectChanges(fields, drafts, removed));
  let scopeRemoved = $derived(scope !== null && removed.has(keyOf(["profiles", scope])));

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
    const value = typeof v === "string" ? v : JSON.stringify(v);
    return { value, origin };
  }
  function originText(o: FieldOrigin | undefined): string {
    if (!o) return "";
    if (o.history && o.history.length > 1) return o.history.map(([l, op]) => `${layerLabel(l)} ${op}`).join(" → ");
    return layerLabel(o.layer) + (o.op && o.op !== "replace" ? ` ${o.op}` : "");
  }

  function addEntry(f: Field) {
    const name = (newNames[f.key] ?? "").trim();
    if (!name) return;
    extra[f.key] = [...(extra[f.key] ?? []), name];
    newNames[f.key] = "";
  }
  function toggleRemove(key: string) {
    const s = new Set(removed);
    if (s.has(key)) s.delete(key);
    else s.add(key);
    removed = s;
    review = null;
  }

  function addProfile() {
    const name = newProfile.trim();
    if (!/^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(name)) {
      error = "Profile names are lowercase letters, digits and dashes.";
      return;
    }
    newProfile = "";
    error = null;
    reset();
    scope = name;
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
</script>

{#snippet leaf(f: Field)}
  {@const d = draft(f)}
  {@const r = resolved(f)}
  <div class="field" class:changed={changed(f)}>
    <label for={f.key} title={f.description}>{f.label}</label>
    <div class="input">
      {#if f.kind === "enum"}
        <select id={f.key} value={d.unset ? "" : d.text} onchange={(e) => (e.currentTarget.value === "" ? usePreset(f) : edit(f, e.currentTarget.value))}>
          <option value="">{r ? `preset: ${r.value}` : "not set"}</option>
          {#each f.options ?? [] as o}
            <option value={o}>{o}</option>
          {/each}
        </select>
      {:else if f.kind === "bool"}
        <select id={f.key} value={d.unset ? "" : d.text} onchange={(e) => (e.currentTarget.value === "" ? usePreset(f) : edit(f, e.currentTarget.value))}>
          <option value="">{r ? `preset: ${r.value}` : "not set"}</option>
          <option value="true">true</option>
          <option value="false">false</option>
        </select>
      {:else if f.kind === "list" || f.kind === "map"}
        <textarea
          id={f.key}
          rows={Math.min(6, Math.max(2, d.text.split("\n").length + 1))}
          placeholder={d.unset ? (r ? (f.kind === "map" ? "" : r.value) : f.kind === "map" ? "NAME=value, one per line" : "one per line") : ""}
          value={d.text}
          oninput={(e) => edit(f, e.currentTarget.value)}
        ></textarea>
      {:else}
        <input
          id={f.key}
          list={f.examples ? `${f.key}-examples` : undefined}
          placeholder={d.unset && r ? r.value : ""}
          value={d.text}
          oninput={(e) => edit(f, e.currentTarget.value)}
        />
        {#if f.examples}
          <datalist id={`${f.key}-examples`}>
            {#each f.examples as x}
              <option value={x}></option>
            {/each}
          </datalist>
        {/if}
      {/if}
      {#if pending.errors[f.key]}
        <span class="bad">expected {pending.errors[f.key]}</span>
      {/if}
    </div>
    <div class="origin">
      {#if d.unset}
        {#if r}<span title="Not set in agent.yaml: this is what the earlier layers give">{originText(r.origin) || "default"}</span>{/if}
      {:else}
        <span>{changed(f) ? "edited" : originText(r?.origin) || "this file"}</span>
        <button class="link" title="Remove from agent.yaml, so the preset decides" onclick={() => usePreset(f)}>use preset</button>
      {/if}
    </div>
  </div>
{/snippet}

{#snippet node(f: Field)}
  {#if f.kind === "group"}
    <fieldset class:removed={removed.has(f.key)}>
      <legend>
        {f.label}
        {#if f.removable}
          <button class="link" onclick={() => toggleRemove(f.key)}>{removed.has(f.key) ? "keep" : "remove"}</button>
        {/if}
      </legend>
      {#if !removed.has(f.key)}
        {#each f.children ?? [] as c (c.key)}
          {@render node(c)}
        {/each}
      {/if}
    </fieldset>
  {:else if f.kind === "dict"}
    <fieldset>
      <legend title={f.description}>{f.label}</legend>
      {#each f.children ?? [] as c (c.key)}
        {@render node(c)}
      {/each}
      <div class="add">
        <input placeholder="NEW_NAME" bind:value={newNames[f.key]} />
        <button onclick={() => addEntry(f)}>Add</button>
      </div>
    </fieldset>
  {:else}
    {@render leaf(f)}
  {/if}
{/snippet}

<div class="settings">
  <div class="bar">
    <label>
      Editing
      <select
        value={scope ?? ""}
        onchange={(e) => {
          reset();
          scope = e.currentTarget.value === "" ? null : e.currentTarget.value;
        }}
      >
        <option value="">agent.yaml (base)</option>
        {#each profiles as p}
          <option value={p}>profile {p}</option>
        {/each}
        {#if scope !== null && !profiles.includes(scope)}
          <option value={scope}>profile {scope} (new)</option>
        {/if}
      </select>
    </label>
    <input class="small" placeholder="new profile" bind:value={newProfile} onkeydown={(e) => e.key === "Enter" && addProfile()} />
    {#if scope !== null && profiles.includes(scope)}
      <button class="link" onclick={() => toggleRemove(keyOf(["profiles", scope!]))}>
        {scopeRemoved ? "keep this profile" : "remove this profile"}
      </button>
    {/if}
    <span class="spacer"></span>
    {#if view?.resolved}
      <span class="muted">preset {view.resolved.preset}{view.resolved.profile ? `, profile ${view.resolved.profile}` : ""}</span>
    {/if}
    <button disabled={!view?.file || (changesToSend().length === 0) || Object.keys(pending.errors).length > 0} onclick={showReview}>
      Review {changesToSend().length || ""} change{changesToSend().length === 1 ? "" : "s"}
    </button>
    <button class="link" disabled={Object.keys(drafts).length === 0 && removed.size === 0} onclick={reset}>Discard</button>
  </div>

  {#if error}
    <p class="error">{error}</p>
  {/if}

  {#if review}
    <div class="review" role="dialog" aria-label="Changes to agent.yaml">
      <p>agent.yaml will change like this:</p>
      <pre class="diff">{#each review.diff as l}<span class:plus={l.op === "+"} class:minus={l.op === "-"} class:gap={l.op === "…"}>{l.op === "…" ? "…" : `${l.op} ${l.text}`}
</span>{/each}</pre>
      <p class="muted">Changes that widen access ask for approval at the next Start.</p>
      <button disabled={saving} onclick={save}>{saving ? "Saving…" : "Save"}</button>
      <button class="link" onclick={() => (review = null)}>Back</button>
    </div>
  {:else if scopeRemoved}
    <p class="muted">Profile {scope} will be removed from agent.yaml.</p>
  {:else}
    <div class="form">
      {#each fields as f (f.key)}
        {@render node(f)}
      {/each}
    </div>
  {/if}
</div>

<style>
  .settings {
    display: flex;
    flex-direction: column;
    min-height: 0;
    flex: 1;
    font-size: 12px;
  }
  .bar {
    display: flex;
    gap: 6px;
    align-items: center;
    margin-bottom: 6px;
  }
  .spacer {
    flex: 1;
  }
  .muted {
    color: var(--muted);
  }
  input.small {
    width: 9em;
  }
  .form {
    overflow: auto;
    min-height: 0;
  }
  fieldset {
    border: 1px solid var(--border);
    margin: 0 0 6px;
    padding: 4px 8px;
  }
  fieldset.removed {
    opacity: 0.5;
  }
  legend {
    font-weight: 600;
  }
  .field {
    display: grid;
    grid-template-columns: 11em minmax(12em, 1fr) 14em;
    gap: 6px;
    align-items: start;
    padding: 2px 0;
  }
  .field.changed label {
    font-weight: 600;
  }
  .field.changed label::after {
    content: " •";
  }
  .input {
    display: flex;
    flex-direction: column;
  }
  .input input,
  .input select,
  .input textarea {
    font: inherit;
    font-family: var(--mono, monospace);
  }
  .origin {
    color: var(--muted);
  }
  .bad,
  .error {
    color: var(--danger);
    white-space: pre-wrap;
  }
  .add {
    display: flex;
    gap: 4px;
    margin-top: 4px;
  }
  button.link {
    font-size: 11px;
    padding: 0 6px;
  }
  .review {
    overflow: auto;
  }
  .diff {
    font-family: var(--mono, monospace);
    background: var(--surface, transparent);
    padding: 6px;
    margin: 4px 0;
  }
  .diff .plus {
    color: var(--ok, green);
  }
  .diff .minus {
    color: var(--danger);
  }
  .diff .gap {
    color: var(--muted);
  }
</style>
