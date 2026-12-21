<script lang="ts">
  import {
    backend,
    layerLabel,
    type AgentAuthStatus,
    type Change,
    type InitPreview,
    type ResolvedView,
    type SessionStatus,
  } from "./lib/backend";
  import Activity from "./lib/Activity.svelte";
  import Preview from "./lib/Preview.svelte";
  import Settings from "./lib/Settings.svelte";
  import Terminal from "./lib/Terminal.svelte";
  import { onMount } from "svelte";

  let repo = $state("");
  let profile = $state("");
  let view = $state<ResolvedView | null>(null);
  let session = $state<SessionStatus | null>(null);
  /** The repo `session` belongs to. */
  let sessionRepo = $state("");
  let notes = $state<string[]>([]);
  let approval = $state<{ changes: Change[]; digest: string } | null>(null);
  let error = $state<string | null>(null);
  let loading = $state(false);
  // Agent CLI updates: newest on npm, and a version installed but not yet in use.
  let latest = $state<string | null>(null);
  let installed = $state<string | null>(null);
  let updating = $state(false);
  // Agent sign-in (per user, kept by the daemon in the keychain).
  let auth = $state<AgentAuthStatus | null>(null);
  let connecting = $state(false);
  let credential = $state("");
  let secret = $state("");
  // Bottom drawer: the session's activity log, the settings form, or the resolved spec.
  let drawer = $state<"activity" | "settings" | "spec">("activity");
  // A repo without agent.yaml: the starter `fortling init` would write, for review.
  let init = $state<InitPreview | null>(null);

  onMount(() => {
    let unlisten: (() => void) | undefined;
    backend
      .onMenu((action) => (action === "open-project" ? pick() : closeProject(true)))
      .then((u) => (unlisten = u))
      .catch((err) => (error = String(err)));
    restore();
    return () => unlisten?.();
  });

  // At launch, reopen the last project that opened with an agent.yaml. Only
  // opened, as when chosen: nothing runs until Start (D59).
  async function restore() {
    const last = await backend.lastProject().catch(() => null);
    if (!last || repo) return;
    const c = await backend.repoCheck(last.repo).catch(() => null);
    if (!c?.hasSpec) {
      // Moved, deleted, or its agent.yaml is gone: start empty.
      backend.setLastProject(null, null).catch(() => {});
      return;
    }
    repo = last.repo;
    profile = last.profile ?? "";
    await openOnly();
  }

  /** Close the project in this window. A running agent keeps running in the
   * daemon, as when the window closes. `forget`: don't reopen it at launch. */
  function closeProject(forget: boolean) {
    repo = "";
    profile = "";
    view = null;
    auth = null;
    session = null;
    sessionRepo = "";
    notes = [];
    approval = null;
    connecting = false;
    init = null;
    error = null;
    latest = null;
    installed = null;
    if (forget) backend.setLastProject(null, null).catch(() => {});
  }

  async function chooseInitAgent(agent: string) {
    loading = true;
    try {
      init = await backend.initPreview(repo, agent);
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }

  async function createSpec() {
    if (!init) return;
    loading = true;
    error = null;
    try {
      await backend.initSave(repo, init.agent, init.text);
    } catch (err) {
      error = String(err);
      return;
    } finally {
      loading = false;
    }
    await openOnly();
  }

  // After agent.yaml is saved (Settings, "Allow this host"): show the new
  // resolved spec. A running session picks the change up at the next Start,
  // which asks for approval if it widens access; nothing restarts by itself.
  async function afterSaved() {
    view = await backend.resolveSpec(repo, profile || null).catch(() => null);
    if (session) notes = [...notes.filter((n) => !n.startsWith("agent.yaml saved")), "agent.yaml saved: click Start to apply"];
  }

  /** The repo's agent sign-in status (whether a credential is stored; never its value). */
  async function loadAuth() {
    const agent = view ? valueAt("/agent/name") : null;
    auth = agent ? ((await backend.authList().catch(() => [])).find((a) => a.agent === agent) ?? null) : null;
  }

  /** The repo's agent sign-in, and whether Start must wait for Connect. */
  async function checkAuth(): Promise<boolean> {
    await loadAuth();
    if (!auth || !view) return true;
    // A repo that defines the secret itself manages it (fortling secrets set).
    const repoManaged = auth.credentials.some((c) => {
      const o = view!.origins[`/secrets/${c.env}/from`];
      return o && o.layer.kind !== "user";
    });
    const chosen = auth.credentials.find((c) => c.id === auth!.selected);
    if (repoManaged || chosen?.stored) return true;
    credential = chosen?.id ?? auth.credentials[0].id;
    connecting = true;
    return false;
  }

  async function connect(e: SubmitEvent) {
    e.preventDefault();
    if (!auth) return;
    loading = true;
    error = null;
    try {
      auth = await backend.authConnect(auth.agent, credential, secret || null);
      secret = "";
      connecting = false;
    } catch (err) {
      error = String(err);
      return;
    } finally {
      loading = false;
    }
    await start(null);
  }

  async function checkUpdates(s: SessionStatus) {
    latest = null;
    installed = null;
    if (!s.agent_version || s.agent_pinned) return;
    try {
      const agents = await backend.agentsList(true);
      const a = agents.find((x) => x.name === s.agent);
      latest = a?.latest ?? null;
      if (a?.current && a.current !== s.agent_version) installed = a.current;
    } catch {
      // Offline or npm unreachable: no update hint.
    }
  }

  async function update() {
    if (!session) return;
    updating = true;
    error = null;
    try {
      installed = await backend.agentUpdate(session.agent);
    } catch (err) {
      error = String(err);
    } finally {
      updating = false;
    }
  }

  // Leaf rows of the resolved view, in pointer order.
  let rows = $derived(
    view
      ? Object.entries(view.origins)
          .filter(([ptr]) => !/\/\d+$/.test(ptr))
          .sort(([a], [b]) => a.localeCompare(b))
      : [],
  );

  function valueAt(ptr: string): string {
    let v: unknown = view?.value;
    for (const seg of ptr.split("/").slice(1)) {
      const key = seg.replaceAll("~1", "/").replaceAll("~0", "~");
      v = (v as Record<string, unknown> | undefined)?.[key];
    }
    return typeof v === "string" ? v : JSON.stringify(v);
  }

  // Choosing a repo only opens it: its resolved spec, settings and sign-in
  // status. Nothing runs, and no credential is read, until Start.
  async function pick() {
    try {
      const dir = await backend.pickRepo();
      if (dir) {
        repo = dir;
        await openOnly();
      }
    } catch (err) {
      error = String(err);
    }
  }

  async function openOnly() {
    error = null;
    approval = null;
    connecting = false;
    init = null;
    if (session && sessionRepo !== repo) {
      session = null;
      notes = [];
    }
    if (!repo) {
      view = null;
      auth = null;
      return;
    }
    try {
      const c = await backend.repoCheck(repo);
      if (!c.hasSpec) {
        // Offer the starter agent.yaml; declining closes the project.
        view = null;
        auth = null;
        init = await backend.initPreview(repo, null);
        return;
      }
      view = await backend.resolveSpec(repo, profile || null);
      await loadAuth();
      backend.setLastProject(c.dir, profile || null).catch(() => {});
    } catch (err) {
      view = null;
      auth = null;
      error = String(err);
    }
  }

  async function open(e: SubmitEvent) {
    e.preventDefault();
    await start(null);
  }

  // `fortling up`, then the agent terminal. Widening changes wait for approval.
  async function start(approve: string | null) {
    loading = true;
    error = null;
    approval = null;
    const p = profile || null;
    try {
      view = await backend.resolveSpec(repo, p).catch(() => null);
      if (!(await checkAuth())) return;
      const r = await backend.openRepo(repo, p, approve);
      if (r.kind === "needsApproval") {
        approval = { changes: r.changes, digest: r.digest };
        return;
      }
      notes = [...r.actions.filter((a) => a !== "no changes"), ...r.warnings];
      session = r.session;
      sessionRepo = repo;
      checkUpdates(r.session);
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }
</script>

<div class="shell">
  <header>
    <form onsubmit={open}>
      <button type="button" onclick={pick} disabled={loading}>Choose repository…</button>
      <input placeholder="Repository path" bind:value={repo} onchange={openOnly} required />
      <input placeholder="Profile (optional)" bind:value={profile} onchange={openOnly} class="narrow" />
      <button type="submit" disabled={loading || !view}>{loading ? "Starting…" : "Start"}</button>
    </form>
    {#if session}
      <p class="session">
        <code>{session.id}</code> · {session.phase} · {session.agent}{session.agent_version
          ? ` ${session.agent_version}`
          : ""}{session.agent_pinned ? " (pinned)" : ""} · {session.isolation}
        {#if installed && installed !== session.agent_version}
          <button class="link" onclick={() => start(null)} disabled={loading}>Restart agent to use {installed}</button>
        {:else if latest && session.agent_version && latest !== session.agent_version}
          <button class="link" onclick={update} disabled={updating}>
            {updating ? `Installing ${latest}…` : `Update to ${latest}`}
          </button>
        {/if}
        {#if auth}
          · {auth.selected
            ? `signed in: ${auth.credentials.find((c) => c.id === auth!.selected)?.label}`
            : "not signed in"}
          <button class="link" onclick={() => ((credential = auth!.selected ?? auth!.credentials[0].id), (connecting = true))}
            >Change</button
          >
        {/if}
        {#each notes as n}<span class="note">{n}</span>{/each}
      </p>
    {:else if view}
      <p class="session">
        Not started · {view.preset} preset{view.profile ? ` · profile ${view.profile}` : ""}
        {#if auth}
          · {auth.agent}: {auth.credentials.find((c) => c.id === auth!.selected)?.stored
            ? `signed in (${auth.credentials.find((c) => c.id === auth!.selected)?.label})`
            : "not signed in"}
        {/if}
      </p>
    {/if}
  </header>

  <main>
    <section class="terminal" aria-label="Agent terminal">
      {#if init}
        <div class="approval init" role="dialog" aria-label="Create agent.yaml">
          <h2>This repository has no agent.yaml</h2>
          <p>
            agent.yaml says which agent runs here and what its sandbox may reach. This starter was made from what's in
            the repository. Review it before creating it; you can change it later in Settings.
          </p>
          <label class="agent-choice">
            Agent
            <select value={init.agent} onchange={(e) => chooseInitAgent(e.currentTarget.value)} disabled={loading}>
              {#each init.agents as a}<option value={a.name}>{a.label}</option>{/each}
            </select>
          </label>
          <pre class="yaml">{init.text}</pre>
          <div class="actions">
            <button onclick={createSpec} disabled={loading}>Create agent.yaml</button>
            <button onclick={() => closeProject(false)} disabled={loading}>Don't create (close project)</button>
          </div>
        </div>
      {:else if connecting && auth}
        {@const chosen = auth.credentials.find((c) => c.id === credential)}
        <form class="approval" onsubmit={connect} aria-label="Connect {auth.label}">
          <h2>Connect {auth.label}</h2>
          <p>
            Your credential is kept in this computer's keychain and used for every repo that runs {auth.label}. The
            sandbox only sees a placeholder; the real value is sent only to {(chosen?.hosts ?? auth.hosts).join(", ")}.
          </p>
          {#each auth.credentials as c}
            <label class="choice">
              <input type="radio" name="credential" value={c.id} bind:group={credential} />
              {c.label}{c.stored ? " (stored)" : ""}
            </label>
          {/each}
          {#if chosen}
            <p class="how">{chosen.how}</p>
            <input
              type="password"
              autocomplete="off"
              placeholder={chosen.stored ? "Leave empty to keep the stored value" : `Paste ${chosen.label}`}
              bind:value={secret}
              required={!chosen.stored}
            />
          {/if}
          <div class="actions">
            <button type="submit" disabled={loading}>{session ? "Save and restart agent" : "Connect and start"}</button>
            <button type="button" onclick={() => ((connecting = false), (secret = ""))} disabled={loading}>Cancel</button>
          </div>
        </form>
      {:else if approval}
        <div class="approval" role="dialog" aria-label="Approve access">
          <h2>
            {approval.changes.filter((c) => c.direction === "widen").every((c) => c.field.startsWith("agent catalog:"))
              ? "An agent catalog update asks to send your credential to a new host"
              : "This agent.yaml asks for more access"}
          </h2>
          <p>Review what the sandbox would be allowed to do before starting it.</p>
          <ul>
            {#each approval.changes as c}
              <li class={c.direction}>
                <span class="badge">{c.direction}</span>
                <code>{c.field}</code>
                {c.summary}
              </li>
            {/each}
          </ul>
          <div class="actions">
            <button onclick={() => start(approval!.digest)} disabled={loading}>Approve and start</button>
            <button onclick={() => (approval = null)} disabled={loading}>Cancel</button>
          </div>
        </div>
      {:else if session}
        {#key session.id}
          <Terminal session={session.id} />
        {/key}
      {:else}
        <p class="placeholder">
          {view ? "Click Start to run the agent in its sandbox." : "Open a repository (File › Open Project…) to start its agent."}
        </p>
      {/if}
    </section>
    <section class="preview" aria-label="Preview">
      {#if session && !approval}
        {#key session.id}
          <Preview session={session.id} />
        {/key}
      {:else}
        <p class="placeholder">Previews of dev servers appear here.</p>
      {/if}
    </section>
  </main>

  <footer aria-label="Session drawer">
    <div class="tabs" role="tablist">
      <button role="tab" aria-selected={drawer === "activity"} class:active={drawer === "activity"} onclick={() => (drawer = "activity")}
        >Activity</button
      >
      <button role="tab" aria-selected={drawer === "settings"} class:active={drawer === "settings"} onclick={() => (drawer = "settings")}
        >Settings</button
      >
      <button role="tab" aria-selected={drawer === "spec"} class:active={drawer === "spec"} onclick={() => (drawer = "spec")}
        >Resolved spec</button
      >
    </div>
    {#if error}
      <p class="error">{error}</p>
    {/if}
    {#if drawer === "activity"}
      {#if session}
        {#key session.id}
          <Activity session={session.id} {repo} profile={profile || null} onAllowed={afterSaved} />
        {/key}
      {:else}
        <p class="placeholder">Start a repository's agent to see what it does: commands, file changes, network requests.</p>
      {/if}
    {:else if drawer === "settings"}
      {#if repo && view}
        {#key repo}
          <Settings {repo} profile={profile || null} onSaved={afterSaved} />
        {/key}
      {:else}
        <p class="placeholder">Open a repository with an agent.yaml to edit its settings.</p>
      {/if}
    {:else if view}
      {#each view.warnings as w}
        <p class="warning">{w}</p>
      {/each}
      <table>
        <thead><tr><th>Field</th><th>Value</th><th>Set by</th></tr></thead>
        <tbody>
          {#each rows as [ptr, origin]}
            <tr>
              <td><code>{ptr}</code></td>
              <td><code>{valueAt(ptr)}</code></td>
              <td>
                {#if origin.history && origin.history.length > 1}
                  {origin.history.map(([l, op]) => `${layerLabel(l)} ${op}`).join(" → ")}
                {:else}
                  {layerLabel(origin.layer)}{origin.op ? ` ${origin.op}` : ""}
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    {:else}
      <p class="placeholder">Open a repository with an agent.yaml to see its resolved spec.</p>
    {/if}
  </footer>
</div>

<style>
  .shell {
    display: grid;
    grid-template-rows: auto 1fr 35%;
    height: 100vh;
  }
  header {
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
  }
  .session {
    margin: 6px 0 0;
    font-size: 12px;
    color: var(--muted);
  }
  button.link {
    margin-left: 8px;
    font-size: 12px;
    padding: 1px 6px;
  }
  .note {
    margin-left: 10px;
    color: var(--warn);
  }
  .approval {
    padding: 16px;
    color: var(--term-fg);
  }
  .init {
    height: 100%;
    box-sizing: border-box;
    display: flex;
    flex-direction: column;
  }
  .agent-choice {
    margin-bottom: 8px;
  }
  .yaml {
    flex: 1;
    min-height: 0;
    overflow: auto;
    margin: 0 0 10px;
    padding: 8px;
    font-size: 12px;
    border: 1px solid var(--border);
  }
  .approval h2 {
    margin: 0 0 4px;
    font-size: 15px;
  }
  .approval ul {
    list-style: none;
    padding: 0;
  }
  .approval li {
    padding: 4px 0;
  }
  .choice {
    display: block;
    padding: 2px 0;
  }
  .how {
    font-size: 12px;
    opacity: 0.8;
  }
  .approval input[type="password"] {
    width: 100%;
    margin-bottom: 8px;
  }
  .badge {
    display: inline-block;
    min-width: 62px;
    font-size: 11px;
    text-transform: uppercase;
    opacity: 0.8;
  }
  .approval li.widen .badge {
    color: #ffd60a;
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  form {
    display: flex;
    gap: 8px;
  }
  input {
    flex: 1;
  }
  .narrow {
    flex: 0 0 180px;
  }
  main {
    display: grid;
    grid-template-columns: 1fr 1fr;
    min-height: 0;
  }
  .terminal {
    background: var(--term-bg);
    color: var(--term-fg);
    border-right: 1px solid var(--border);
    padding: 0;
    overflow: hidden;
  }
  .terminal .placeholder {
    padding: 12px;
  }
  section,
  footer {
    padding: 12px;
    overflow: auto;
  }
  section.preview {
    padding: 0;
    overflow: hidden;
  }
  footer {
    border-top: 1px solid var(--border);
    display: flex;
    flex-direction: column;
    min-height: 0;
  }
  footer > :global(.activity),
  footer > :global(.settings) {
    flex: 1;
  }
  .tabs {
    display: flex;
    gap: 4px;
    margin-bottom: 6px;
  }
  .tabs button {
    font-size: 12px;
    padding: 1px 8px;
  }
  .tabs button.active {
    font-weight: 600;
  }
  .placeholder {
    color: var(--muted);
  }
  .terminal .placeholder {
    color: inherit;
    opacity: 0.6;
  }
  .error {
    color: var(--danger);
    white-space: pre-wrap;
  }
  .warning {
    color: var(--warn);
    margin: 0 0 4px;
  }
  table {
    border-collapse: collapse;
    width: 100%;
    font-size: 12px;
  }
  th,
  td {
    text-align: left;
    padding: 3px 8px;
    border-bottom: 1px solid var(--border);
  }
  th {
    color: var(--muted);
    font-weight: 500;
  }
</style>
