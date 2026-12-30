<script lang="ts">
  // The window's top bar: the project, the profile, the agent with Start/Stop,
  // and the window's own buttons. Its menus are drawn over the panes.
  import { agentLine } from "./agentLine";
  import type { AgentAuthStatus, GithubStatus, RecentProject, SessionStatus } from "./backend";
  import Icon from "./Icon.svelte";
  import { shortcutLabel } from "./layout";
  import { phaseLabel } from "./phase";

  let {
    repo,
    dir,
    name,
    recent,
    profiles,
    profile = $bindable(),
    ready,
    session,
    running,
    loading,
    startDisabled,
    startLabel,
    agentLabel,
    auth,
    github,
    update,
    updating,
    inSettings,
    panelOpen,
    menu = $bindable(),
    mac,
    openKey,
    onOpen,
    onRecent,
    onCloseProject,
    onProfile,
    onStart,
    onStop,
    onUpdate,
    onSignIn,
    onGithub,
    onSettings,
    onAgentSettings,
    onCommands,
    onPanel,
  }: {
    repo: string;
    dir: string;
    name: string;
    recent: RecentProject[];
    profiles: string[];
    profile: string;
    /** agent.yaml was read. */
    ready: boolean;
    session: SessionStatus | null;
    running: boolean;
    loading: boolean;
    startDisabled: boolean;
    startLabel: string;
    agentLabel: string;
    auth: AgentAuthStatus | null;
    github: GithubStatus | null;
    /** A newer agent CLI; `ready`: installed, used after a restart. */
    update: { version: string; ready: boolean } | null;
    updating: boolean;
    inSettings: boolean;
    panelOpen: boolean;
    menu: "project" | "agent" | null;
    mac: boolean;
    openKey: string;
    onOpen: () => void;
    onRecent: (r: RecentProject) => void;
    onCloseProject: () => void;
    onProfile: () => void;
    onStart: () => void;
    onStop: () => void;
    onUpdate: () => void;
    onSignIn: () => void;
    onGithub: () => void;
    onSettings: () => void;
    onAgentSettings: () => void;
    onCommands: () => void;
    onPanel: () => void;
  } = $props();

  let chosen = $derived(auth?.credentials.find((c) => c.id === auth!.selected) ?? null);
  let missing = $derived(session?.agent_cli === "missing");
  let others = $derived(recent.filter((r) => r.repo !== dir));

  const nameOf = (path: string) => path.split("/").filter(Boolean).pop() ?? path;
  const home = (path: string) => path.replace(/^\/(Users|home)\/[^/]+/, "~");

  /** Close the menu, then act. */
  function choose(action: () => void) {
    menu = null;
    action();
  }
</script>

<header>
  <svg class="logo" width="20" height="20" viewBox="0 0 32 32" fill="var(--accent)" aria-hidden="true"><path fill-rule="evenodd" d="M3 8h6v4h4V8h6v4h4V8h6v21H3zM12 29v-6a4 4 0 0 1 8 0v6z"></path></svg>
  {#if repo}
    <div class="anchor">
      <button class="chip" aria-haspopup="menu" aria-expanded={menu === "project"} title={dir || repo} onclick={() => (menu = menu === "project" ? null : "project")}>
        <span class="pname">{name}</span>
        <Icon name="chevron" size={13} />
      </button>
      {#if menu === "project"}
        <button class="backdrop" aria-label="Close menu" onclick={() => (menu = null)}></button>
        <div class="menu" role="menu">
          <p class="mono">{home(dir || repo)}</p>
          <button role="menuitem" onclick={() => choose(onOpen)}>Open project…<kbd>{openKey}</kbd></button>
          <button role="menuitem" onclick={() => choose(onCloseProject)}>Close project</button>
          {#if others.length}
            <hr />
            <p>Recent</p>
            {#each others as r (r.repo)}
              <button role="menuitem" onclick={() => choose(() => onRecent(r))}>
                {nameOf(r.repo)}<span class="muted mono">{home(r.repo)}</span>
              </button>
            {/each}
          {/if}
        </div>
      {/if}
    </div>
    {#if profiles.length && ready}
      <label class="profile muted">
        Profile
        <select bind:value={profile} onchange={onProfile} disabled={loading}>
          <option value="">None</option>
          {#each profiles as p}<option value={p}>{p}</option>{/each}
        </select>
      </label>
    {/if}
  {:else}
    <span class="pname">fortling</span>
  {/if}
  <span class="spacer"></span>
  {#if ready}
    {#if running && session}
      <div class="anchor">
        <button class="chip" aria-haspopup="menu" aria-expanded={menu === "agent"} onclick={() => (menu = menu === "agent" ? null : "agent")}>
          {#if missing}
            <span class="dot busy"></span>
            <span class="missing">{agentLine(agentLabel, session, null)}</span>
          {:else}
            <span class="dot running"></span>
            <span>{agentLabel}<span class="visually-hidden"> is running</span></span>
          {/if}
          {#if update}<span class="badge">Update</span>{/if}
          <Icon name="chevron" size={13} />
        </button>
        {#if menu === "agent"}
          <button class="backdrop" aria-label="Close menu" onclick={() => (menu = null)}></button>
          <div class="menu right" role="menu">
            <p>{agentLine(agentLabel, session, chosen?.stored ? chosen.label : null)}</p>
            {#if update?.ready}
              <button role="menuitem" disabled={loading} onclick={() => choose(onStart)}>Restart to use {update.version}</button>
            {:else if update}
              <button role="menuitem" disabled={updating} onclick={onUpdate}>
                {updating ? `Installing ${update.version}…` : `Update to ${update.version}`}
              </button>
            {/if}
            {#if auth}<button role="menuitem" onclick={() => choose(onSignIn)}>Change sign-in…</button>{/if}
            {#if github}
              <button role="menuitem" onclick={() => choose(onGithub)}>
                {github.connected ? "Change GitHub connection…" : "Connect GitHub…"}
              </button>
            {/if}
            <button role="menuitem" onclick={() => choose(onAgentSettings)}>Agent settings</button>
          </div>
        {/if}
      </div>
      <button class="btn small" onclick={onStop} disabled={loading}>
        <svg width="10" height="10" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true"><rect width="10" height="10" rx="2"></rect></svg>
        Stop
      </button>
    {:else}
      <span class="muted">{loading ? "" : phaseLabel(session?.phase)}</span>
      <button class="btn small primary" onclick={onStart} disabled={startDisabled}>
        <svg width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5v14l12-7z"></path></svg>
        {loading ? "Starting…" : startLabel}
      </button>
    {/if}
    <span class="rule"></span>
  {/if}
  <button class="iconbtn" aria-label="Commands" title="Commands ({shortcutLabel('palette', mac)})" onclick={onCommands}>
    <Icon name="search" />
  </button>
  {#if ready}
    <button class="iconbtn" aria-label="Settings" title="Settings" aria-pressed={inSettings} onclick={onSettings}>
      <Icon name="settings" />
    </button>
    <button
      class="iconbtn"
      aria-label="Side panel"
      title="Side panel ({shortcutLabel('panel', mac)})"
      aria-pressed={panelOpen}
      disabled={inSettings}
      onclick={onPanel}
    >
      <Icon name="panel" />
    </button>
  {/if}
</header>

<style>
  header {
    flex: none;
    height: 44px;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 0 8px 0 14px;
  }
  .logo {
    flex: none;
  }
  .spacer {
    flex: 1;
  }
  .anchor {
    position: relative;
    min-width: 0;
  }
  .chip {
    display: flex;
    align-items: center;
    gap: 8px;
    height: 28px;
    max-width: 320px;
    padding: 0 8px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    white-space: nowrap;
    cursor: pointer;
  }
  .chip:hover,
  .chip[aria-expanded="true"] {
    background: var(--hover);
  }
  .missing {
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--warn);
  }
  .pname {
    overflow: hidden;
    text-overflow: ellipsis;
    font-size: 14px;
    font-weight: 600;
  }
  .badge {
    padding: 1px 6px;
    border-radius: 4px;
    background: var(--accent-soft);
    color: var(--accent);
    font-size: 11px;
    font-weight: 600;
  }
  .menu.right {
    right: 0;
  }
  .rule {
    width: 1px;
    height: 18px;
    margin: 0 4px;
    background: var(--border);
  }
  .profile {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
  }
  .profile select {
    height: 26px;
    min-height: 26px;
    padding: 0 6px;
    color: var(--fg);
    font-size: 12px;
  }
</style>
