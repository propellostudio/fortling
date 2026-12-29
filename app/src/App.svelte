<script lang="ts">
  // A window, showing one project (File › New Window for another): a header with the
  // project switcher and Start/Stop, the agent terminal and the preview side by
  // side, and a drawer with Activity and Access. Settings is a full view.
  // Connect, approval and the new-agent.yaml review are sheets over the window.
  import {
    backend,
    type AgentAuthStatus,
    type GithubStatus,
    type Change,
    type DaemonStatus,
    type InitPreview,
    type Projects,
    type RecentProject,
    type ResolvedView,
    type SessionStatus,
  } from "./lib/backend";
  import AccessSummary from "./lib/AccessSummary.svelte";
  import Activity from "./lib/Activity.svelte";
  import ApproveSheet from "./lib/ApproveSheet.svelte";
  import ConnectSheet from "./lib/ConnectSheet.svelte";
  import GitHubSheet from "./lib/GitHubSheet.svelte";
  import InitSheet from "./lib/InitSheet.svelte";
  import { choose, customize, type InitChoices } from "./lib/initDraft";
  import { pendingNotice } from "./lib/pending";
  import Preview from "./lib/Preview.svelte";
  import { duration, phaseLabel } from "./lib/phase";
  import Settings from "./lib/Settings.svelte";
  import Terminal from "./lib/Terminal.svelte";
  import Welcome from "./lib/Welcome.svelte";
  import { onMount } from "svelte";

  let repo = $state("");
  /** `repo`, canonical, as the daemon and the recent list know it. */
  let dir = $state("");
  let profile = $state("");
  let profiles = $state<string[]>([]);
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
  let connectInitial = $state("");
  // The GitHub connection of the repository agent.yaml names.
  let github = $state<GithubStatus | null>(null);
  /** The sheet is open; "start": Start is waiting for it. */
  let githubSheet = $state<"start" | "edit" | null>(null);
  /** Repositories the person chose to go without, until the app closes. */
  const githubSkipped = new Set<string>();
  // A repo without agent.yaml: the starter `fortling init` would write, for review.
  let init = $state<InitPreview | null>(null);
  /** The draft is open in the settings form (Customize). */
  let customizing = $state(false);
  /** Start found no agent.yaml, though the project was open: declining keeps it open. */
  let specGone = $state(false);
  let page = $state<"session" | "settings">("session");
  let drawer = $state<"activity" | "access">("activity");
  let projects = $state<Projects>({ recent: [] });
  let switcher = $state(false);
  let terminal = $state<ReturnType<typeof Terminal> | null>(null);

  /** Set while the running daemon is another version than the app (after an update). */
  let outdated = $state<DaemonStatus | null>(null);
  let restarted = $state(false);

  let running = $derived(session?.phase === "running");
  let expired = $derived(session?.phase === "expired");
  let startLabel = $derived(expired ? "Restart" : "Start");
  let pending = $derived(running && session ? pendingNotice(session) : null);
  let sheetOpen = $derived(!!init || (connecting && !!auth) || !!approval);
  let name = $derived(nameOf(dir || repo));
  let agentLabel = $derived(auth?.label ?? (view ? valueAt("/agent/name") : "The agent"));
  let chosen = $derived(auth?.credentials.find((c) => c.id === auth!.selected) ?? null);
  let signIn = $derived(
    auth
      ? chosen?.stored
        ? `${auth.label}: signed in with ${chosen.label}.`
        : `${auth.label} is not connected yet. Start asks for it.`
      : null,
  );

  function nameOf(path: string): string {
    return path.split("/").filter(Boolean).pop() ?? path;
  }
  function home(path: string): string {
    return path.replace(/^\/(Users|home)\/[^/]+/, "~");
  }

  onMount(() => {
    const offs: (() => void)[] = [];
    backend
      .onMenu((action) => (action === "open-project" ? pick() : closeProject(true)))
      .then((u) => offs.push(u))
      .catch((err) => (error = String(err)));
    backend
      .onDrop(dropped)
      .then((u) => offs.push(u))
      .catch(() => {});
    restore();
    checkDaemon();
    // The daemon stops sandboxes and watches agent.yaml on its own: keep up.
    const poll = setInterval(refreshSession, 2000);
    offs.push(() => clearInterval(poll));
    // Other windows open projects and restart the daemon too.
    const refocused = () => {
      loadProjects();
      if (outdated) checkDaemon();
    };
    window.addEventListener("focus", refocused);
    offs.push(() => window.removeEventListener("focus", refocused));
    return () => offs.forEach((u) => u());
  });

  // Starts the daemon if it isn't running, and notices one from before an update.
  async function checkDaemon() {
    try {
      const s = await backend.daemonStatus();
      outdated = s.daemon === s.app ? null : s;
    } catch (err) {
      error = String(err);
    }
  }

  async function restartDaemon() {
    loading = true;
    error = null;
    try {
      const s = await backend.daemonRestart();
      outdated = s.daemon === s.app ? null : s;
      restarted = true;
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }

  async function loadProjects() {
    projects = await backend.projects().catch(() => projects);
  }

  // At launch, reopen the project this window had, unless it was closed.
  // Only opened: nothing runs until Start (D59).
  async function restore() {
    await loadProjects();
    const last = await backend.projectRestore().catch(() => null);
    if (!last || repo) return;
    const c = await backend.repoCheck(last.repo).catch(() => null);
    if (!c?.hasSpec) {
      // Moved, deleted, or its agent.yaml is gone: start empty, and forget it.
      await backend.projectClosed(last.repo).catch(() => {});
      await loadProjects();
      return;
    }
    await openPath(last.repo, last.profile ?? "");
  }

  // With a project open, files are for its agent: never switch projects. With
  // none open, a folder opens as one (D74).
  function dropped(paths: string[]) {
    error = null;
    if (!repo) {
      openPath(paths[0], "");
    } else if (!running) {
      error = "Start the agent to attach files.";
    } else if (!terminal) {
      error = "Go back to the agent's terminal to attach files.";
    } else {
      terminal.attach(paths);
    }
  }

  async function openPath(path: string, p: string) {
    switcher = false;
    // Checked first: a path that cannot be opened leaves the open project as it is.
    try {
      await backend.repoCheck(path);
    } catch (err) {
      error = String(err);
      return;
    }
    if (!(await backend.projectShow(path).catch(() => true))) return;
    repo = path;
    profile = p;
    page = "session";
    await openOnly();
  }

  /** Close the project in this window. A running agent keeps running in the
   * daemon, as when the window closes. `forget`: don't reopen it at launch. */
  function closeProject(forget: boolean) {
    repo = "";
    dir = "";
    profile = "";
    profiles = [];
    view = null;
    auth = null;
    session = null;
    sessionRepo = "";
    notes = [];
    approval = null;
    connecting = false;
    github = null;
    githubSheet = null;
    init = null;
    customizing = false;
    specGone = false;
    error = null;
    latest = null;
    installed = null;
    switcher = false;
    page = "session";
    backend.projectShow(null).catch(() => {});
    if (forget) backend.projectClosed(null).catch(() => {});
    loadProjects();
  }

  async function refreshSession() {
    const id = session?.id;
    if (!id || loading) return;
    const s = (await backend.sessionsList().catch(() => [])).find((x) => x.id === id);
    if (s && session?.id === id && !loading) {
      session = s;
    }
  }

  // After agent.yaml is saved (Settings, "Allow this host"): apply it to a
  // running session, asking for approval if it widens access. Otherwise only
  // show the new resolved spec: nothing runs until Start (D59).
  async function afterSaved() {
    if (running && !loading) {
      await loadProfiles();
      await start(null);
      return;
    }
    view = await backend.resolveSpec(repo, profile || null).catch(() => null);
    await Promise.all([loadGithub(), loadProfiles()]);
    if (session) notes = [...notes.filter((n) => !n.startsWith("agent.yaml saved")), `agent.yaml saved: click ${startLabel} to apply`];
  }

  async function loadProfiles() {
    const s = await backend.settingsLoad(repo, null).catch(() => null);
    profiles = Object.keys((s?.file?.profiles as Record<string, unknown> | undefined) ?? {});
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
    const selected = auth.credentials.find((c) => c.id === auth!.selected);
    if (repoManaged || selected?.stored) return true;
    openConnect();
    return false;
  }

  async function loadGithub() {
    const declared = (view?.value as { github?: { repository?: string } } | undefined)?.github?.repository;
    github = declared ? await backend.githubStatus(declared).catch(() => null) : null;
  }

  /** agent.yaml names a repository the person has not connected (or skipped). */
  function githubWanted(): boolean {
    if (!github || !view || (github.connected && github.stored)) return false;
    // A repo that provides GH_TOKEN itself manages it.
    const own = view.origins["/secrets/GH_TOKEN/from"] ?? view.origins["/agent/env/GH_TOKEN"];
    if (own && own.layer.kind !== "user") return false;
    return !githubSkipped.has(github.repository);
  }

  async function setGithub(connected: boolean, value: string | null) {
    if (!github) return;
    const then = githubSheet;
    loading = true;
    error = null;
    try {
      github = await backend.githubConnect(github.repository, connected, value);
      githubSheet = null;
      if (!connected) githubSkipped.add(github.repository);
    } catch (err) {
      error = String(err);
      return;
    } finally {
      loading = false;
    }
    if (then === "start") await start(null);
    else await afterSaved();
  }

  async function skipGithub() {
    const then = githubSheet;
    githubSheet = null;
    if (!github) return;
    githubSkipped.add(github.repository);
    if (then === "start") await start(null);
  }

  // Settings named (or removed) the repository: ask for the token first, so
  // that the approval which follows covers a working connection.
  async function githubChanged(repository: string | null) {
    view = await backend.resolveSpec(repo, profile || null).catch(() => null);
    await loadGithub();
    if (repository && github) {
      githubSkipped.delete(github.repository);
      if (!(github.connected && github.stored)) {
        githubSheet = "edit";
        return;
      }
    }
    await afterSaved();
  }

  function openConnect() {
    if (!auth) return;
    connectInitial = auth.selected ?? auth.credentials[0].id;
    connecting = true;
  }

  async function connect(credential: string, value: string | null) {
    if (!auth) return;
    loading = true;
    error = null;
    try {
      auth = await backend.authConnect(auth.agent, credential, value);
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
    switcher = false;
    try {
      const picked = await backend.pickRepo();
      if (picked) await openPath(picked, "");
    } catch (err) {
      error = String(err);
    }
  }

  async function openOnly() {
    error = null;
    approval = null;
    connecting = false;
    githubSheet = null;
    init = null;
    customizing = false;
    specGone = false;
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
      dir = c.dir;
      if (!c.hasSpec) {
        // Offer the starter agent.yaml; declining closes the project.
        view = null;
        auth = null;
        github = null;
        profile = "";
        profiles = [];
        init = await backend.initPreview(repo, {});
        return;
      }
      view = await backend.resolveSpec(repo, profile || null);
      await Promise.all([loadAuth(), loadGithub(), loadProfiles()]);
      // Offered on opening too; nothing starts from here (D59).
      if (githubWanted()) githubSheet = "edit";
      backend.projectOpened(c.dir, profile || null).catch(() => {});
      // Already running in the daemon (started earlier), or stopped by the
      // time limit: show it.
      if (!session) {
        const sessions = await backend.sessionsList().catch(() => []);
        const s = sessions.find((x) => x.spec_path === `${c.dir}/agent.yaml` && (x.phase === "running" || x.phase === "expired"));
        if (s) {
          session = s;
          sessionRepo = repo;
          if (s.phase === "running") checkUpdates(s);
        }
      }
    } catch (err) {
      view = null;
      auth = null;
      error = String(err);
    }
  }

  // Render the draft with other choices; true if they could be used.
  async function renderInit(choices: InitChoices): Promise<boolean> {
    if (!init) return false;
    const r = repo;
    loading = true;
    error = null;
    try {
      const next = await backend.initPreview(r, choices);
      // Closed or switched to another project meanwhile.
      if (!init || repo !== r) return false;
      init = next;
      return true;
    } catch (err) {
      error = String(err);
      return false;
    } finally {
      loading = false;
    }
  }

  // agent.yaml was deleted while the project was open: offer a new one.
  async function offerSpec() {
    loading = true;
    error = null;
    try {
      const r = repo;
      if ((await backend.repoCheck(r)).hasSpec) {
        // Restored meanwhile.
        if (repo === r) await openOnly();
        return;
      }
      const next = await backend.initPreview(r, {});
      if (repo !== r) return;
      // The new file has none of the old one's profiles.
      profile = "";
      profiles = [];
      specGone = true;
      init = next;
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }

  function declineInit() {
    if (!specGone) return closeProject(false);
    init = null;
    error = null;
  }

  async function createSpec() {
    if (!init) return;
    loading = true;
    error = null;
    try {
      await backend.initSave(repo, init.choices, init.text);
    } catch (err) {
      error = String(err);
      return;
    } finally {
      loading = false;
    }
    await openOnly();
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
      await loadGithub();
      if (githubWanted()) {
        githubSheet = "start";
        return;
      }
      const r = await backend.openRepo(repo, p, approve);
      if (r.kind === "noSpec") {
        await offerSpec();
        return;
      }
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

  async function stop() {
    if (!session) return;
    loading = true;
    error = null;
    try {
      session = await backend.sessionStop(session.id);
      notes = [];
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }
</script>

<div class="shell">
  <header>
    <svg class="logo" width="22" height="22" viewBox="0 0 32 32" fill="var(--accent)" aria-hidden="true"><path fill-rule="evenodd" d="M3 8h6v4h4V8h6v4h4V8h6v21H3zM12 29v-6a4 4 0 0 1 8 0v6z"></path></svg>
    {#if repo}
      <div class="switcher">
        <button class="project" aria-haspopup="menu" aria-expanded={switcher} onclick={() => (switcher = !switcher)}>
          <span class="pname">{name}</span>
          <span class="ppath mono">{home(dir || repo)}</span>
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true"><path d="M6 9l6 6 6-6"></path></svg>
        </button>
        {#if switcher}
          <button class="backdrop" aria-label="Close menu" onclick={() => (switcher = false)}></button>
          <div class="menu" role="menu">
            <button role="menuitem" onclick={pick}>Open Project…<span class="muted">⌘O</span></button>
            {#each projects.recent.filter((r) => r.repo !== dir) as r (r.repo)}
              <button role="menuitem" onclick={() => openPath(r.repo, r.profile ?? "")}>
                {nameOf(r.repo)}<span class="muted mono">{home(r.repo)}</span>
              </button>
            {/each}
            <hr />
            <button role="menuitem" onclick={() => closeProject(true)}>Close Project</button>
          </div>
        {/if}
      </div>
      {#if profiles.length && view}
        <label class="profile muted">
          Profile
          <select bind:value={profile} onchange={openOnly} disabled={loading}>
            <option value="">None</option>
            {#each profiles as p}<option value={p}>{p}</option>{/each}
          </select>
        </label>
      {/if}
    {:else}
      <span class="brand">fortling</span>
      <span class="muted small">No project open</span>
    {/if}
    <span class="spacer"></span>
    {#if view}
      <span class="status">
        {#if loading && !running}
          <span class="dot busy"></span>Starting…
        {:else if running}
          <span class="dot running"></span>Running
        {:else}
          <span class="dot"></span>{phaseLabel(session?.phase)}
        {/if}
      </span>
      {#if running && session}
        <span class="muted small">
          {agentLabel}{session.agent_version ? ` ${session.agent_version}` : ""}{session.agent_pinned ? " (pinned)" : ""}{chosen?.stored
            ? ` · signed in with ${chosen.label.toLowerCase()}`
            : ""}
        </span>
        {#if auth}<button class="linkbtn" onclick={openConnect}>Change sign-in</button>{/if}
        {#if installed && installed !== session.agent_version}
          <button class="linkbtn" onclick={() => start(null)} disabled={loading}>Restart to use {installed}</button>
        {:else if latest && session.agent_version && latest !== session.agent_version}
          <button class="linkbtn" onclick={update} disabled={updating}>
            {updating ? `Installing ${latest}…` : `Update to ${latest}`}
          </button>
        {/if}
        <button class="btn" onclick={stop} disabled={loading}>Stop</button>
      {:else}
        <button class="btn primary" onclick={() => start(null)} disabled={loading || sheetOpen}>
          <svg width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M7 5v14l12-7z"></path></svg>
          {loading ? "Starting…" : startLabel}
        </button>
      {/if}
    {/if}
  </header>

  {#if error || notes.length || outdated || pending}
    <div class="banner" role="status">
      {#if outdated && restarted}
        <p class="note">Quit and reopen fortling to finish updating to {outdated.daemon}.</p>
      {:else if outdated}
        <p class="note">
          fortling was updated to {outdated.app}, but {outdated.daemon} is still running in the background. Restarting it
          interrupts running agents; their sandboxes and files stay.
          <button class="linkbtn" onclick={restartDaemon} disabled={loading}>Restart now</button>
        </p>
      {/if}
      {#if error}<p class="error">{error}</p>{/if}
      {#if pending}
        <p class="note">
          {pending.text}
          {#if pending.action}
            <button class="linkbtn" onclick={() => start(null)} disabled={loading || sheetOpen}>{pending.action}</button>
          {/if}
        </p>
      {/if}
      {#each notes as n}<p class="note">{n}</p>{/each}
    </div>
  {/if}

  {#if !repo}
    <Welcome recent={projects.recent} onOpen={pick} onRecent={(r: RecentProject) => openPath(r.repo, r.profile ?? "")} />
  {:else if init && customizing}
    <Settings
      {repo}
      {name}
      profile={null}
      draft={{
        text: init.text,
        apply: async (changes) => {
          if (!init) return;
          if (!(await renderInit(customize(init.choices, changes)))) {
            // Shown in the form, not also in the banner.
            const why = error ?? "could not use these changes";
            error = null;
            throw new Error(why);
          }
          customizing = false;
        },
      }}
      onBack={() => {
        customizing = false;
        error = null;
      }}
    />
  {:else if page === "settings" && view}
    <Settings
      {repo}
      {name}
      profile={profile || null}
      onSaved={afterSaved}
      onBack={() => (page = "session")}
      onSignIn={auth ? openConnect : undefined}
      onGithub={github ? () => (githubSheet = "edit") : undefined}
      {github}
      onGithubRepository={githubChanged}
      onGithubDisconnect={() => setGithub(false, null)}
      signInKey={`${auth?.selected ?? ""}:${auth?.credentials.map((c) => c.stored).join(",") ?? ""}:${github?.connected ?? ""}`}
    />
  {:else}
    <main>
      <section class="terminal" aria-label="Agent terminal">
        {#if running && session}
          {#key session.id}
            <Terminal bind:this={terminal} session={session.id} />
          {/key}
        {:else}
          <div class="empty">
            <h2>{loading ? "Starting the sandbox…" : expired ? "Time limit reached" : `${agentLabel} runs here`}</h2>
            <p>
              {#if loading}
                The first start builds the image, which takes a minute or two.
              {:else if expired && session}
                The sandbox was stopped after {duration(session.timeout_secs)}, the limit set by
                runtime.resources.timeout. Your project files are unchanged. Restart starts the sandbox and
                {agentLabel} again.
              {:else if session?.phase === "stopped"}
                The sandbox is stopped. Click Start to run it again.
              {:else if view}
                Click Start to create the sandbox and open {agentLabel} in it. The first start builds the image, which
                takes a minute or two.
              {:else}
                This project needs an agent.yaml before its agent can run.
              {/if}
            </p>
            {#if expired && !loading}
              <button class="btn primary" onclick={() => start(null)} disabled={sheetOpen}>Restart</button>
            {/if}
            {#if specGone && !init && !loading}
              <button class="btn" onclick={offerSpec}>Create agent.yaml…</button>
            {/if}
          </div>
        {/if}
      </section>
      <section class="preview" aria-label="Preview">
        {#if running && session && !sheetOpen && !switcher}
          {#key session.id}
            <Preview session={session.id} />
          {/key}
        {:else}
          <p class="empty-note">
            {expired
              ? "The sandbox reached its time limit, so its dev servers stopped."
              : "When the agent starts a dev server, its page shows up here."}
          </p>
        {/if}
      </section>
    </main>

    <footer aria-label="Session drawer">
      <div class="tabs" role="tablist">
        <button role="tab" aria-selected={drawer === "activity"} class:active={drawer === "activity"} onclick={() => (drawer = "activity")}>Activity</button>
        <button role="tab" aria-selected={drawer === "access"} class:active={drawer === "access"} onclick={() => (drawer = "access")}>Access</button>
        <button role="tab" aria-selected="false" onclick={() => (page = "settings")} disabled={!view}>Settings</button>
      </div>
      <div class="drawer">
        {#if drawer === "activity"}
          {#if session}
            {#key session.id}
              <Activity
                session={session.id}
                {repo}
                profile={profile || null}
                onAllowed={afterSaved}
                onGithub={github && !github.connected ? () => (githubSheet = "edit") : undefined}
              />
            {/key}
          {:else}
            <p class="muted pad">Start the agent to see what it does: commands, file changes, network requests.</p>
          {/if}
        {:else if view}
          <div class="pad">
            {#each view.warnings as w}<p class="note">{w}</p>{/each}
            <AccessSummary value={view.value} variant="cards" {signIn} />
          </div>
        {:else}
          <p class="muted pad">Open a project with an agent.yaml to see what its sandbox may do.</p>
        {/if}
      </div>
    </footer>
  {/if}
</div>

{#if init && !customizing}
  <InitSheet
    {init}
    {name}
    dir={home(dir || repo)}
    busy={loading}
    {error}
    onChoose={(choice) => renderInit(choose(init!.choices, choice))}
    onCustomize={() => (customizing = true)}
    onCreate={createSpec}
    onDecline={declineInit}
    declineLabel={specGone ? "Not now" : "Don't create"}
  />
{:else if init}
  <!-- Customize shows the draft in the page. -->
{:else if connecting && auth}
  <ConnectSheet
    {auth}
    initial={connectInitial}
    restart={!!session && running}
    busy={loading}
    onConnect={connect}
    onCancel={() => (connecting = false)}
  />
{:else if githubSheet && github}
  <GitHubSheet
    status={github}
    restart={!!session && running}
    busy={loading}
    skipLabel={githubSheet === "start" ? "Start without GitHub" : "Not now"}
    onConnect={(value) => setGithub(true, value)}
    onDisconnect={() => setGithub(false, null)}
    onSkip={skipGithub}
  />
{:else if approval}
  <ApproveSheet
    changes={approval.changes}
    {name}
    busy={loading}
    onApprove={() => start(approval!.digest)}
    onCancel={() => (approval = null)}
  />
{/if}

<style>
  .shell {
    display: flex;
    flex-direction: column;
    height: 100vh;
  }
  header {
    height: 56px;
    flex: none;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 0 16px;
    border-bottom: 1px solid var(--border);
    background: var(--surface);
  }
  .logo {
    flex: none;
  }
  .brand {
    font-weight: 600;
    font-size: 15px;
  }
  .small {
    font-size: 13px;
  }
  .spacer {
    flex: 1;
  }
  .switcher {
    position: relative;
    min-width: 0;
  }
  .project {
    display: flex;
    align-items: center;
    gap: 10px;
    height: 40px;
    max-width: 480px;
    padding: 0 10px;
    border: 0;
    border-radius: 8px;
    background: transparent;
    cursor: pointer;
  }
  .project:hover {
    background: var(--sunken);
  }
  .pname {
    font-weight: 600;
    font-size: 15px;
  }
  .ppath {
    font-size: 12px;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .backdrop {
    position: fixed;
    inset: 0;
    z-index: 19;
    border: 0;
    background: transparent;
  }
  .menu {
    position: absolute;
    top: 44px;
    left: 0;
    z-index: 20;
    min-width: 300px;
    padding: 6px;
    display: flex;
    flex-direction: column;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 10px;
    box-shadow: 0 12px 32px rgba(0, 0, 0, 0.16);
  }
  .menu button {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 16px;
    padding: 9px 10px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  .menu button:hover {
    background: var(--sunken);
  }
  .menu .mono {
    font-size: 12px;
  }
  .menu hr {
    width: 100%;
    margin: 4px 0;
    border: 0;
    border-top: 1px solid var(--border-soft);
  }
  .profile {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
  }
  .profile select {
    min-height: 32px;
    color: var(--fg);
  }
  .status {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
    white-space: nowrap;
  }
  .banner {
    flex: none;
    padding: 8px 16px;
    border-bottom: 1px solid var(--border);
    background: var(--surface);
    font-size: 13px;
  }
  .banner p {
    margin: 0;
  }
  .note {
    color: var(--warn);
    margin: 0 0 4px;
  }
  main {
    flex: 1;
    min-height: 0;
    display: flex;
  }
  .terminal {
    flex: 1 1 50%;
    min-width: 0;
    background: var(--term-bg);
    color: var(--term-fg);
    overflow: hidden;
  }
  .empty {
    height: 100%;
    max-width: 420px;
    margin: 0 auto;
    padding: 32px;
    display: flex;
    flex-direction: column;
    justify-content: center;
    gap: 10px;
  }
  .empty h2 {
    margin: 0;
    font-size: 16px;
    font-weight: 600;
    color: #f2f3ee;
  }
  .empty p {
    margin: 0;
    line-height: 1.55;
    color: var(--term-muted);
  }
  .preview {
    flex: 1 1 50%;
    min-width: 0;
    border-left: 1px solid var(--border);
    background: var(--sunken);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .empty-note {
    margin: auto;
    max-width: 320px;
    padding: 32px;
    text-align: center;
    line-height: 1.55;
    color: var(--muted);
  }
  footer {
    height: 260px;
    flex: none;
    display: flex;
    flex-direction: column;
    border-top: 1px solid var(--border);
    background: var(--surface);
  }
  .tabs {
    display: flex;
    gap: 4px;
    padding: 4px 12px 0;
    border-bottom: 1px solid var(--border-soft);
  }
  .tabs button {
    padding: 10px 12px;
    border: 0;
    border-bottom: 2px solid transparent;
    background: transparent;
    font-size: 13px;
    color: var(--muted);
    cursor: pointer;
  }
  .tabs button.active {
    font-weight: 600;
    color: var(--fg);
    border-bottom-color: var(--accent);
  }
  .drawer {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
  }
  .pad {
    padding: 16px 20px;
    margin: 0;
  }
</style>
