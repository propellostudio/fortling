<script lang="ts">
  // Settings → GitHub: connect the open project's repository without typing
  // it. agent.yaml names the repository; the token is each person's own.
  import type { GithubView } from "./githubState";

  let {
    view,
    busy,
    onUse,
    onToken,
    onDisconnect,
    onRemove,
  }: {
    view: GithubView;
    busy: boolean;
    /** Name `repository` in agent.yaml, then connect it. */
    onUse: (repository: string) => void;
    onToken: () => void;
    onDisconnect: () => void;
    onRemove: () => void;
  } = $props();

  let typed = $state("");

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (typed.trim()) onUse(typed.trim());
  }
</script>

<div class="github">
  {#if view.kind === "offer"}
    <p>Let the agent push and open pull requests in <code>{view.repository}</code>.</p>
    <div>
      <button class="btn large primary" onclick={() => onUse(view.repository)} disabled={busy}>Connect GitHub</button>
    </div>
    <p class="muted small">
      Adds the repository to agent.yaml and asks for your token. The token stays in your keychain.
    </p>
  {:else if view.kind === "noRemote"}
    <p>This project has no GitHub remote.</p>
    <details>
      <summary>Name a repository anyway</summary>
      <form class="line" onsubmit={submit}>
        <label class="visually-hidden" for="github-repository">Repository</label>
        <input id="github-repository" class="mono" placeholder="owner/name" bind:value={typed} />
        <button class="btn" type="submit" disabled={busy || !typed.trim()}>Connect</button>
      </form>
    </details>
  {:else}
    <p>
      <code>{view.repository}</code>:
      {view.connected ? "connected with your token." : "this project uses GitHub. Connect your account."}
    </p>
    <div class="line">
      {#if view.connected}
        <button class="btn" onclick={onToken} disabled={busy}>Change token</button>
        <button class="btn" onclick={onDisconnect} disabled={busy}>Disconnect</button>
      {:else}
        <button class="btn large primary" onclick={onToken} disabled={busy}>Connect</button>
      {/if}
    </div>
    {#if view.other}
      <p class="warn">
        This checkout's <code>origin</code> is <code>{view.other}</code>. Switching edits agent.yaml, which your team
        shares, and needs approval again.
      </p>
      <div>
        <button class="btn" onclick={() => onUse(view.other!)} disabled={busy}>Use {view.other}</button>
      </div>
    {/if}
    <div>
      <button class="linkbtn" onclick={onRemove} disabled={busy}>Remove from project</button>
    </div>
  {/if}
</div>

<style>
  .github {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }
  .github p {
    margin: 0;
  }
  .line {
    display: flex;
    gap: 8px;
    margin-top: 4px;
  }
</style>
