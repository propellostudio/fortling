<script lang="ts">
  // Connect an agent's sign-in: pick a credential, follow its steps, paste the
  // value. The daemon keeps it in the keychain; the sandbox sees a placeholder.
  import type { AgentAuthStatus } from "./backend";

  let {
    auth,
    initial,
    restart,
    busy,
    onConnect,
    onCancel,
  }: {
    auth: AgentAuthStatus;
    initial: string;
    restart: boolean;
    busy: boolean;
    onConnect: (credential: string, value: string | null) => void;
    onCancel: () => void;
  } = $props();

  // svelte-ignore state_referenced_locally
  let credential = $state(initial);
  let secret = $state("");
  let copied = $state(false);

  let chosen = $derived(auth.credentials.find((c) => c.id === credential) ?? auth.credentials[0]);
  // The catalog's `how` text, split on `code` spans; the first one is the command to copy.
  let how = $derived(chosen.how.split("`").map((text, i) => ({ text, code: i % 2 === 1 })));
  let command = $derived(how.find((p) => p.code)?.text ?? null);

  async function copy() {
    if (!command) return;
    try {
      await navigator.clipboard.writeText(command);
      copied = true;
      setTimeout(() => (copied = false), 1500);
    } catch {
      // No clipboard access: the command is shown to copy by hand.
    }
  }

  function submit(e: SubmitEvent) {
    e.preventDefault();
    onConnect(chosen.id, secret || null);
  }
</script>

<div class="scrim">
  <div class="sheet" role="dialog" aria-modal="true" aria-labelledby="connect-title">
  <form class="form" onsubmit={submit}>
    <div class="sheet-head">
      <h1 id="connect-title">Connect {auth.label}</h1>
      <p>Once, for every project on this computer that runs {auth.label}.</p>
    </div>
    <div class="sheet-body body">
      {#if auth.credentials.length > 1}
        <fieldset class="choices">
          <legend class="visually-hidden">How to sign in</legend>
          {#each auth.credentials as c}
            <label class="choice" class:on={c.id === chosen.id}>
              <span class="choice-title">
                <input type="radio" name="credential" value={c.id} bind:group={credential} />
                {c.label}
              </span>
              {#if c.stored}<span class="muted tag">Stored on this computer</span>{/if}
            </label>
          {/each}
        </fieldset>
      {/if}
      <p class="how">
        {#each how as p}{#if p.code}<code>{p.text}</code>{:else}{p.text}{/if}{/each}
      </p>
      {#if command}
        <div class="command">
          <span class="mono">{command}</span>
          <button type="button" class="btn small" onclick={copy}>{copied ? "Copied" : "Copy"}</button>
        </div>
      {/if}
      <label class="field">
        {chosen.label}
        <input
          type="password"
          autocomplete="off"
          class="mono"
          placeholder={chosen.stored ? "Leave empty to keep the stored value" : `Paste it here`}
          bind:value={secret}
          required={!chosen.stored}
        />
      </label>
      <div class="note-box">
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="var(--accent)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true" class="lock"><rect x="5" y="11" width="14" height="10" rx="2"></rect><path d="M8 11V8a4 4 0 018 0v3"></path></svg>
        <span>
          Kept in this computer's keychain. The sandbox only ever sees a placeholder; fortling swaps in the real value
          on requests to <strong>{(chosen.hosts.length ? chosen.hosts : auth.hosts).join(", ")}</strong>, and nowhere
          else.
        </span>
      </div>
    </div>
    <div class="sheet-foot">
      <button type="button" class="btn large" onclick={onCancel} disabled={busy}>Cancel</button>
      <button type="submit" class="btn large primary" disabled={busy}>
        {restart ? "Save and restart agent" : "Connect and start"}
      </button>
    </div>
  </form>
  </div>
</div>

<style>
  .form {
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .choices {
    margin: 0;
    padding: 0;
    border: 0;
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 10px;
  }
  .choice {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 14px;
    border: 1px solid var(--field-border);
    border-radius: 10px;
    cursor: pointer;
  }
  .choice.on {
    border: 2px solid var(--accent);
    padding: 13px;
    background: var(--accent-tint);
  }
  .choice-title {
    display: flex;
    align-items: center;
    gap: 8px;
    font-weight: 500;
  }
  .choice input {
    margin: 0;
    accent-color: var(--accent);
  }
  .tag {
    font-size: 12.5px;
  }
  .how {
    margin: 0;
    line-height: 1.5;
  }
  .command {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 6px 6px 12px;
    border-radius: 8px;
    background: var(--sunken);
  }
  .command .mono {
    flex: 1;
    font-size: 13px;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    font-weight: 500;
  }
  .field input {
    height: 44px;
    font-weight: 400;
  }
  .lock {
    flex: none;
    margin-top: 1px;
  }
  strong {
    font-weight: 600;
  }
</style>
