<script lang="ts">
  // A repo without agent.yaml: the starter `fortling init` would write, in
  // plain words and as the file, with the choices worth making before it
  // exists. The rest is in Customize. Nothing is written until Create (D62, D68).
  import AccessSummary from "./AccessSummary.svelte";
  import { presetLine } from "./access";
  import type { InitPreview } from "./backend";
  import type { InitChoice } from "./initDraft";

  let {
    init,
    name,
    dir,
    busy,
    error,
    onChoose,
    onCreate,
    onCustomize,
    onDecline,
    declineLabel,
  }: {
    init: InitPreview;
    name: string;
    dir: string;
    busy: boolean;
    error: string | null;
    /** Render the file again with this change; false if it can't be used. */
    onChoose: (change: InitChoice) => Promise<boolean>;
    onCreate: () => void;
    /** Open the draft in the full settings form. */
    onCustomize: () => void;
    onDecline: () => void;
    declineLabel: string;
  } = $props();

  const OTHER = "other";
  let otherImage = $state(false);
  let imageText = $state("");
  let hostText = $state("");

  let open = $derived(init.presets.find((p) => p.name === init.preset)?.open ?? false);
  let found = $derived(init.images.filter((i) => i.marker));
  // Typed but not in the file yet: Create would silently leave it out.
  let unapplied = $derived(
    otherImage && imageText.trim() !== init.image
      ? "Use the image you typed, or pick one from the list."
      : hostText.trim()
        ? "Add the host you typed, or clear it."
        : null,
  );

  function pickImage(value: string) {
    otherImage = value === OTHER;
    if (otherImage) imageText = "";
    else onChoose({ image: value });
  }
  function useImage(e: SubmitEvent) {
    e.preventDefault();
    if (!busy && imageText.trim()) onChoose({ image: imageText.trim() });
  }
  async function addHost(e: SubmitEvent) {
    e.preventDefault();
    const host = hostText.trim();
    if (busy || !host) return;
    if (await onChoose({ allow: [...init.allow, host] })) hostText = "";
  }
</script>

<div class="scrim">
  <div class="sheet wide" role="dialog" aria-modal="true" aria-labelledby="init-title">
    <div class="sheet-head head">
      <h1 id="init-title">{name} has no agent.yaml</h1>
      <p>
        agent.yaml says which agent runs here and what its sandbox may reach. This starter comes from what fortling
        found in the folder{init.detected.length ? `: ${init.detected.join(", ")}` : ""}.
      </p>
    </div>
    <div class="cols">
      <div class="left">
        <label class="choice">
          Agent
          <select value={init.agent} onchange={(e) => onChoose({ agent: e.currentTarget.value })} disabled={busy}>
            {#each init.agents as a}<option value={a.name}>{a.label}</option>{/each}
            {#if !init.agents.some((a) => a.name === init.agent)}<option value={init.agent}>{init.agent}</option>{/if}
          </select>
        </label>

        <fieldset class="choice">
          <legend>Access</legend>
          {#each init.presets as p (p.name)}
            <label class="preset" class:on={p.name === init.preset}>
              <input
                type="radio"
                name="preset"
                value={p.name}
                checked={p.name === init.preset}
                onchange={() => onChoose({ preset: p.name })}
                disabled={busy}
              />
              <span>
                <span class="preset-name">{p.name}</span>
                <span class="hint">{presetLine(p, init.gvisor)}</span>
              </span>
            </label>
          {/each}
        </fieldset>

        <div class="choice">
          <label for="init-image">Image</label>
          <select
            id="init-image"
            value={otherImage ? OTHER : init.image}
            onchange={(e) => pickImage(e.currentTarget.value)}
            disabled={busy}
          >
            <optgroup label="Recommended">
              {#each init.images as i}
                <option value={i.image}>{i.label} ({i.image}){i.marker ? `, from ${i.marker}` : ""}</option>
              {/each}
            </optgroup>
            {#if !init.images.some((i) => i.image === init.image)}<option value={init.image}>{init.image}</option>{/if}
            <option value={OTHER}>Other image…</option>
          </select>
          {#if otherImage}
            <form class="line" onsubmit={useImage}>
              <label class="visually-hidden" for="init-other-image">Image name</label>
              <input id="init-other-image" class="mono" placeholder="e.g. ghcr.io/me/dev:1" bind:value={imageText} />
              <button class="btn" type="submit" disabled={busy || !imageText.trim()}>Use</button>
            </form>
            <span class="hint">fortling adds the agent's CLI to it.</span>
          {:else if found.length > 1}
            <span class="hint">
              Found {found.map((i) => i.label).join(" and ")}. An image covers one of them; pick the one the agent works on.
            </span>
          {/if}
        </div>

        <div class="choice">
          <span id="init-hosts">Allowed hosts</span>
          {#if open}<span class="hint">The open preset reaches every host, so this list has no effect with it.</span>{/if}
          {#if init.allow.length}
            <ul aria-labelledby="init-hosts">
              {#each init.allow as h (h)}
                <li>
                  <span class="mono">{h}</span>
                  <button
                    class="iconbtn"
                    aria-label="Remove {h}"
                    onclick={() => onChoose({ allow: init.allow.filter((x) => x !== h) })}
                    disabled={busy}
                  >
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6L6 18"></path></svg>
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
          <form class="line" onsubmit={addHost}>
            <label class="visually-hidden" for="init-host">Add a host</label>
            <input id="init-host" class="mono" placeholder="e.g. github.com" bind:value={hostText} />
            <button class="btn" type="submit" disabled={busy || !hostText.trim()}>Add</button>
          </form>
          <span class="hint">The agent's own hosts are added when you sign in.</span>
        </div>

        {#if init.repository}
          <label class="github">
            <input
              type="checkbox"
              checked={init.choices.github}
              onchange={(e) => onChoose({ github: e.currentTarget.checked })}
              disabled={busy}
            />
            <span>
              Connect GitHub
              <span class="hint">Lets the agent push and open pull requests in {init.repository}.</span>
            </span>
          </label>
        {/if}

        <h2 class="eyebrow">What the sandbox gets</h2>
        <AccessSummary value={init.resolved.value} variant="list" />
        <p class="muted small">
          Memory, extra folders, secrets, environment and profiles are in Customize, and later in Settings. Commit
          agent.yaml with the project: it names secrets but never holds their values.
        </p>
      </div>
      <div class="right">
        <div class="file mono">agent.yaml</div>
        <pre>{init.text}</pre>
      </div>
    </div>
    <div class="sheet-foot foot">
      {#if error}
        <span class="note error" role="alert">{error}</span>
      {:else if unapplied}
        <span class="note muted">{unapplied}</span>
      {:else}
        <span class="where muted">Writes <code>agent.yaml</code> to {dir}</span>
      {/if}
      <button class="btn large" onclick={onDecline} disabled={busy}>{declineLabel}</button>
      <button class="btn large" onclick={onCustomize} disabled={busy || !!unapplied}>Customize…</button>
      <button class="btn large primary" onclick={onCreate} disabled={busy || !!unapplied}>Create agent.yaml</button>
    </div>
  </div>
</div>

<style>
  .wide {
    max-width: 980px;
    height: 100%;
    max-height: 700px;
  }
  .head {
    padding-bottom: 16px;
    border-bottom: 1px solid var(--border-soft);
  }
  .cols {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .left {
    flex: 1 1 50%;
    min-width: 0;
    padding: 20px 28px;
    display: flex;
    flex-direction: column;
    gap: 16px;
    overflow: auto;
  }
  .choice {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin: 0;
    padding: 0;
    border: 0;
    font-size: 13px;
    font-weight: 500;
  }
  .choice legend {
    padding: 0 0 6px;
  }
  .choice select,
  .choice input {
    height: 40px;
    font-weight: 400;
  }
  .github {
    display: flex;
    gap: 8px;
    align-items: flex-start;
    font-size: 13px;
    font-weight: 500;
  }
  .hint {
    display: block;
    font-size: 12.5px;
    font-weight: 400;
    line-height: 1.45;
    color: var(--muted);
  }
  .preset {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 9px 12px;
    border: 1px solid var(--border-soft);
    border-radius: 8px;
    cursor: pointer;
  }
  .preset.on {
    border-color: var(--accent);
    background: var(--accent-tint);
  }
  .preset input {
    height: auto;
    margin: 3px 0 0;
    accent-color: var(--accent);
  }
  .preset-name {
    text-transform: capitalize;
  }
  .line {
    display: flex;
    gap: 8px;
  }
  .line input {
    flex: 1;
    min-width: 0;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
    border: 1px solid var(--border-soft);
    border-radius: 8px;
  }
  li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 2px 4px 2px 12px;
    font-weight: 400;
  }
  li + li {
    border-top: 1px solid var(--border-soft);
  }
  .note {
    flex: 1;
    font-size: 13px;
  }
  .eyebrow {
    margin-top: 4px;
  }
  .small {
    margin: 0;
    font-size: 13px;
  }
  .right {
    flex: 1 1 50%;
    min-width: 0;
    display: flex;
    flex-direction: column;
    border-left: 1px solid var(--border-soft);
    background: var(--sunken);
  }
  .file {
    padding: 10px 16px;
    font-size: 12px;
    color: var(--muted);
    border-bottom: 1px solid var(--border-soft);
  }
  pre {
    flex: 1;
    margin: 0;
    padding: 14px 16px;
    overflow: auto;
    font-size: 11.5px;
    line-height: 1.55;
  }
  .foot {
    border-top: 1px solid var(--border-soft);
    padding-top: 16px;
    padding-bottom: 16px;
  }
  .where {
    flex: 1;
    font-size: 13px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
