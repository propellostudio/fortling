<script lang="ts">
  // Connect GitHub for one repository: paste a fine-grained token. The daemon
  // keeps it in the keychain; the sandbox sees a placeholder.
  import { backend, type GithubStatus } from "./backend";

  let {
    status,
    restart,
    busy,
    skipLabel,
    onConnect,
    onDisconnect,
    onSkip,
  }: {
    status: GithubStatus;
    /** An agent is running: connecting restarts it. */
    restart: boolean;
    busy: boolean;
    skipLabel: string;
    onConnect: (value: string | null) => void;
    onDisconnect: () => void;
    onSkip: () => void;
  } = $props();

  let secret = $state("");
  let openError = $state<string | null>(null);

  async function openTokenPage() {
    openError = null;
    try {
      await backend.githubOpenTokenPage(status.repository);
    } catch (e) {
      openError = String(e);
    }
  }

  function submit(e: SubmitEvent) {
    e.preventDefault();
    onConnect(secret || null);
  }
</script>

<div class="scrim">
  <div class="sheet" role="dialog" aria-modal="true" aria-labelledby="github-title">
    <form class="form" onsubmit={submit}>
      <div class="sheet-head">
        <h1 id="github-title">Connect GitHub</h1>
        <p>For <code>{status.repository}</code>. The agent will be able to push code and open pull requests and issues.</p>
      </div>
      <div class="sheet-body body">
        <div>
          <button type="button" class="btn" onclick={openTokenPage}>Create a token on GitHub ↗</button>
          {#if openError}<p class="error small">{openError}</p>{/if}
        </div>
        <p>The form opens filled in. Choose <strong>Only select repositories</strong>, then check that it has:</p>
        <ul>
          <li>Repository access: only <code>{status.repository}</code></li>
          <li>Contents, Pull requests, Issues: read and write</li>
          <li>Actions: read</li>
          <li>An expiry date</li>
        </ul>
        <label class="field">
          Token
          <input
            type="password"
            autocomplete="off"
            class="mono"
            placeholder={status.stored ? "Leave empty to keep the stored token" : "Paste it here"}
            bind:value={secret}
            required={!status.stored}
          />
        </label>
        <p class="note-box">
          Contents access also allows pushing to the default branch, merging and creating tags, which can start release
          workflows. Protect them with GitHub rulesets.
        </p>
        <p class="muted small">
          Kept in this computer's keychain. The sandbox only ever sees a placeholder; fortling swaps in the real token on
          requests to github.com and api.github.com, and nowhere else.
        </p>
      </div>
      <div class="sheet-foot">
        {#if status.connected}
          <button type="button" class="btn large" onclick={onDisconnect} disabled={busy}>Disconnect</button>
        {/if}
        <button type="button" class="btn large" onclick={onSkip} disabled={busy}>{skipLabel}</button>
        <button type="submit" class="btn large primary" disabled={busy}>
          {restart ? "Save and restart agent" : "Connect"}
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
  .body p,
  .body ul {
    margin: 0;
  }
</style>
