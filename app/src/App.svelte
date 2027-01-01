<script lang="ts">
  // A window, showing one project (File › New Window for another): a header with the
  // project switcher and Start/Stop, the agent terminal beside a panel with
  // Preview, Activity and Access, and a status bar. Settings is a full view.
  // Connect, approval and the new-agent.yaml review are sheets over the window.
  import {
    backend,
    type AgentAuthStatus,
    type GithubStatus,
    type Change,
    type DaemonStatus,
    type InitPreview,
    type LogEntry,
    type Projects,
    type RecentProject,
    type ResolvedView,
    type SessionStatus,
  } from "./lib/backend";
  import { summarize } from "./lib/access";
  import AccessSummary from "./lib/AccessSummary.svelte";
  import { blockedHosts } from "./lib/activity";
  import Activity from "./lib/Activity.svelte";
  import ApproveSheet from "./lib/ApproveSheet.svelte";
  import ConnectSheet from "./lib/ConnectSheet.svelte";
  import GitHubSheet from "./lib/GitHubSheet.svelte";
  import Header from "./lib/Header.svelte";
  import InitSheet from "./lib/InitSheet.svelte";
  import { choose, customize, type InitChoices } from "./lib/initDraft";
  import { applyTheme, clampPanel, loadLayout, saveLayout, shortcut, shortcutLabel, type Theme } from "./lib/layout";
  import Palette, { type Command } from "./lib/Palette.svelte";
  import { pendingNotice } from "./lib/pending";
  import Preview from "./lib/Preview.svelte";
  import { updatable } from "./lib/agentLine";
  import { duration } from "./lib/phase";
  import Settings from "./lib/Settings.svelte";
  import StatusBar from "./lib/StatusBar.svelte";
  import Terminal from "./lib/Terminal.svelte";
  import Welcome from "./lib/Welcome.svelte";
  import Icon from "./lib/Icon.svelte";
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
  type Tab = "preview" | "activity" | "access";
  const tabs: { id: Tab; label: string }[] = [
    { id: "preview", label: "Preview" },
    { id: "activity", label: "Activity" },
    { id: "access", label: "Access" },
  ];
  let tab = $state<Tab>("activity");
  /** The person picked a tab: a new dev server doesn't switch away from it. */
  let tabChosen = false;
  /** The section Settings shows; a new object jumps there again. */
  let settingsSection = $state<{ section: string }>({ section: "network" });
  let layout = $state(loadLayout());
  let resizing = $state(false);
  let main = $state<HTMLElement | null>(null);
  let menu = $state<"project" | "agent" | null>(null);
  let palette = $state(false);
  // Polled for the badges while the agent runs.
  let ports = $state<number[]>([]);
  let blockedLog = $state<LogEntry[]>([]);
  let ignored = $state<string[]>([]);
  /** What Start just did, in the status bar for a few seconds. */
  let flash = $state<string | null>(null);
  let flashTimer: ReturnType<typeof setTimeout> | undefined;
  /** Seconds the sandbox has been starting. */
  let waited = $state(0);
  let projects = $state<Projects>({ recent: [] });
  const mac = navigator.platform.toLowerCase().includes("mac");
  const openKey = mac ? "⌘O" : "Ctrl+O";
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
  /** Something is drawn over the panes; the preview webview would cover it. */
  let covered = $derived(sheetOpen || !!githubSheet || !!menu || palette || resizing);
  let summary = $derived(view ? summarize(view.value) : null);
  let blocked = $derived(session ? blockedHosts(blockedLog, summary?.hosts ?? [], new Set(ignored)) : []);
  let starting = $derived(loading && !running && !!view && !sheetOpen);
  let update = $derived.by(() => {
    if (!running || !session?.agent_version) return null;
    if (installed && installed !== session.agent_version) return { version: installed, ready: true };
    if (latest && latest !== session.agent_version) return { version: latest, ready: false };
    return null;
  });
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
  $effect(() => saveLayout({ ...layout }));
  $effect(() => applyTheme(layout.theme));
  $effect(() => {
    if (!starting) return;
    waited = 0;
    const t = setInterval(() => waited++, 1000);
    return () => clearInterval(t);
  });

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
    const poll = setInterval(() => {
      refreshSession();
      refreshBadges();
    }, 2000);
    offs.push(() => clearInterval(poll));
    // Captured, so that the terminal doesn't get the app's shortcuts.
    window.addEventListener("keydown", onKey, true);
    offs.push(() => window.removeEventListener("keydown", onKey, true));
    const resized = () => resizePanel(layout.panel);
    window.addEventListener("resize", resized);
    offs.push(() => window.removeEventListener("resize", resized));
    // Other windows open projects and restart the daemon too.
    const refocused = () => {
      loadProjects();
      if (outdated) checkDaemon();
    };
    window.addEventListener("focus", refocused);
    offs.push(() => window.removeEventListener("focus", refocused));
    return () => offs.forEach((u) => u());
  });

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape" && menu) menu = null;
    const action = shortcut(e, mac);
    if (!action || sheetOpen || githubSheet) return;
    if (action !== "palette" && (!view || page !== "session")) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (action === "palette") {
      menu = null;
      palette = !palette;
    } else if (action === "panel") togglePanel();
    else showTab(action);
  }

  function showTab(next: Tab) {
    page = "session";
    tab = next;
    tabChosen = true;
    layout.panelOpen = true;
  }

  function togglePanel() {
    layout.panelOpen = !layout.panelOpen;
    tabChosen = true;
  }

  function openSettings(section: string) {
    menu = null;
    settingsSection = { section };
    page = "settings";
  }

  function resizePanel(share: number) {
    if (main) layout.panel = clampPanel(share, main.clientWidth);
  }
  function dragStart(e: PointerEvent) {
    resizing = true;
    (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    e.preventDefault();
  }
  function drag(e: PointerEvent) {
    if (!resizing || !main) return;
    const r = main.getBoundingClientRect();
    resizePanel((r.right - e.clientX) / r.width);
  }
  function dragKey(e: KeyboardEvent) {
    const step = e.key === "ArrowLeft" ? 0.03 : e.key === "ArrowRight" ? -0.03 : 0;
    if (!step) return;
    e.preventDefault();
    resizePanel(layout.panel + step);
  }

  async function refreshBadges() {
    const id = session?.id;
    if (!id || !running) {
      if (ports.length) ports = [];
      return;
    }
    const [log, list] = await Promise.all([
      backend.sessionLog(id, 200, "blocked").catch(() => blockedLog),
      backend.previewList(id).catch(() => null),
    ]);
    if (session?.id !== id || !running) return;
    blockedLog = log;
    if (!list) return;
    const next = list.previews.map((p) => p.port);
    // The first dev server shows itself.
    if (next.length && !ports.length && !tabChosen) {
      tab = "preview";
      layout.panelOpen = true;
    }
    if (next.join() !== ports.join()) ports = next;
  }

  /** Forget what the panel showed of the last project. */
  function resetPanel() {
    ports = [];
    blockedLog = [];
    ignored = [];
    tab = "activity";
    tabChosen = false;
    flash = null;
  }

  function say(text: string) {
    flash = text;
    clearTimeout(flashTimer);
    flashTimer = setTimeout(() => (flash = null), 6000);
  }

  function askForDevServer() {
    terminal?.suggest("Start the dev server in the background and tell me when it is up.");
  }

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
    menu = null;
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
    menu = null;
    page = "session";
    resetPanel();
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
    if (!updatable(s)) return;
    try {
      const agents = await backend.agentsList(true);
      const a = agents.find((x) => x.name === s.agent);
      latest = a?.latest ?? null;
      if (a?.current && a.current !== s.agent_version) installed = a.current;
    } catch {
      // Offline or npm unreachable: no update hint.
    }
  }

  async function updateAgent() {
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
    menu = null;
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
      resetPanel();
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
          if (s.phase === "running") {
            checkUpdates(s);
            refreshBadges();
          }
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
      notes = r.warnings;
      // Routine: the egress allowlist is in Access.
      const done = r.actions.filter((a) => a !== "no changes" && !a.startsWith("egress proxy:")).join(", ");
      if (done) say(done.charAt(0).toUpperCase() + done.slice(1));
      session = r.session;
      sessionRepo = repo;
      checkUpdates(r.session);
      refreshBadges();
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }

  // Stop, then Start: how a running sandbox picks up saved personal files. On
  // the session page, where anything Start asks appears.
  async function restartSandbox() {
    if (loading) return;
    page = "session";
    await stop();
    if (!error) await start(null);
  }

  async function stop() {
    if (!session) return;
    loading = true;
    error = null;
    try {
      session = await backend.sessionStop(session.id);
      notes = [];
      ports = [];
    } catch (err) {
      error = String(err);
    } finally {
      loading = false;
    }
  }
  let commands = $derived.by(() => {
    const list: Command[] = [];
    const add = (group: string, label: string, run: () => void, key?: string) => list.push({ group, label, run, key });
    const inSession = !!view && page === "session";
    if (inSession) {
      if (running) {
        add("Agent", "Attach files…", () => terminal?.pickFiles());
        if (!ports.length) add("Agent", "Ask it to start the dev server", askForDevServer);
        add("Agent", "Stop", stop);
      } else if (!loading && !sheetOpen) {
        add("Agent", startLabel, () => start(null));
      }
      for (const t of tabs) add("View", `Show ${t.label.toLowerCase()}`, () => showTab(t.id), shortcutLabel(t.id, mac));
      add("View", layout.panelOpen ? "Hide the side panel" : "Show the side panel", togglePanel, shortcutLabel("panel", mac));
    }
    if (auth) add("Agent", "Change sign-in…", openConnect);
    if (github) add("Agent", "Change GitHub connection…", () => (githubSheet = "edit"));
    if (inSession) {
      const sections = { network: "Network", secrets: "Secrets", workspace: "Project files", runtime: "Machine", agent: "Agent", yours: "Personal files", resolved: "Resolved spec" };
      for (const [section, label] of Object.entries(sections)) add("Settings", label, () => openSettings(section));
    }
    add("Project", "Open project…", pick, openKey);
    for (const r of projects.recent.filter((r) => r.repo !== dir)) {
      add("Project", `Open ${nameOf(r.repo)}`, () => openPath(r.repo, r.profile ?? ""));
    }
    if (repo) add("Project", "Close project", () => closeProject(true));
    const themes: [Theme, string][] = [["dark", "Dark theme"], ["light", "Light theme"], ["system", "Theme follows the system"]];
    for (const [theme, label] of themes) if (theme !== layout.theme) add("View", label, () => (layout.theme = theme));
    return list;
  });
</script>

<div class="shell">
  <Header
    {repo}
    {dir}
    {name}
    recent={projects.recent}
    {profiles}
    bind:profile
    ready={!!view}
    {session}
    {running}
    {loading}
    startDisabled={loading || sheetOpen}
    {startLabel}
    {agentLabel}
    {auth}
    {github}
    {update}
    {updating}
    inSettings={page === "settings"}
    panelOpen={layout.panelOpen}
    bind:menu
    {mac}
    {openKey}
    onOpen={pick}
    onRecent={(r: RecentProject) => openPath(r.repo, r.profile ?? "")}
    onCloseProject={() => closeProject(true)}
    onProfile={openOnly}
    onStart={() => start(null)}
    onStop={stop}
    onUpdate={updateAgent}
    onSignIn={openConnect}
    onGithub={() => (githubSheet = "edit")}
    onSettings={() => (page === "settings" ? (page = "session") : openSettings("network"))}
    onAgentSettings={() => openSettings("agent")}
    onCommands={() => (palette = true)}
    onPanel={togglePanel}
  />

  {#if error || notes.length || outdated || pending}
    <div class="banners" role="status">
      {#if outdated && restarted}
        <div class="banner"><p>Quit and reopen fortling to finish updating to {outdated.daemon}.</p></div>
      {:else if outdated}
        <div class="banner">
          <p>
            fortling was updated to {outdated.app}, but {outdated.daemon} is still running in the background. Restarting it
            interrupts running agents; their sandboxes and files stay.
          </p>
          <button class="btn small" onclick={restartDaemon} disabled={loading}>Restart now</button>
        </div>
      {/if}
      {#if error}
        <div class="banner bad">
          <Icon name="warning" />
          <p>{error}</p>
          <button class="iconbtn" aria-label="Dismiss" onclick={() => (error = null)}><Icon name="close" size={14} /></button>
        </div>
      {/if}
      {#if pending}
        <div class="banner warn">
          <Icon name="warning" />
          <p>{pending.text}</p>
          {#if pending.action}
            <button class="btn small" onclick={() => start(null)} disabled={loading || sheetOpen}>{pending.action}</button>
          {/if}
        </div>
      {/if}
      {#if notes.length}
        <div class="banner warn">
          <Icon name="warning" />
          <p>{notes.join("\n")}</p>
          <button class="iconbtn" aria-label="Dismiss" onclick={() => (notes = [])}><Icon name="close" size={14} /></button>
        </div>
      {/if}
    </div>
  {/if}

  {#if !repo}
    <Welcome recent={projects.recent} {openKey} onOpen={pick} onRecent={(r: RecentProject) => openPath(r.repo, r.profile ?? "")} />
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
      onRestart={running ? restartSandbox : undefined}
      onBack={() => (page = "session")}
      onSignIn={auth ? openConnect : undefined}
      onGithub={github ? () => (githubSheet = "edit") : undefined}
      {github}
      open={settingsSection}
      onGithubRepository={githubChanged}
      onGithubDisconnect={() => setGithub(false, null)}
      signInKey={`${auth?.selected ?? ""}:${auth?.credentials.map((c) => c.stored).join(",") ?? ""}:${github?.connected ?? ""}`}
    />
  {:else}
    <main class:resizing bind:this={main}>
      <section class="pane terminal" aria-label="Agent terminal">
        {#if running && session}
          {#key session.id}
            <Terminal bind:this={terminal} session={session.id} />
          {/key}
        {:else}
          <div class="empty">
            {#if starting}
              <h2>
                <span class="dot busy"></span>Starting the sandbox
                <span class="mono waited">{Math.floor(waited / 60)}:{String(waited % 60).padStart(2, "0")}</span>
              </h2>
              <p>The first start builds the image, which takes a minute or two. Later starts take seconds.</p>
            {:else if view && summary}
              <h2>
                {expired ? "Time limit reached" : session?.phase === "stopped" ? "The sandbox is stopped" : `${agentLabel} runs here`}
              </h2>
              {#if expired && session}
                <p>
                  The sandbox was stopped after {duration(session.timeout_secs)}, the limit set by
                  runtime.resources.timeout. Your project files are unchanged. Restart starts the sandbox and
                  {agentLabel} again.
                </p>
              {:else}
                <p>Start runs it in a sandbox on this computer, with only this:</p>
              {/if}
              <dl>
                <dt>Files</dt>
                <dd>{summary.files}</dd>
                <dt>Network</dt>
                <dd>{summary.network}</dd>
                <dt>Machine</dt>
                <dd>{summary.machine}</dd>
              </dl>
              <div class="go">
                <button class="btn primary" onclick={() => start(null)} disabled={loading || sheetOpen}>
                  {startLabel} {agentLabel}
                </button>
                <button class="btn quiet" onclick={() => openSettings("network")}>Change access</button>
                {#if specGone && !init && !loading}
                  <button class="btn" onclick={offerSpec}>Create agent.yaml…</button>
                {/if}
              </div>
            {:else}
              <h2>{agentLabel} runs here</h2>
              <p>This project needs an agent.yaml before its agent can run.</p>
              {#if specGone && !init && !loading}
                <div class="go"><button class="btn" onclick={offerSpec}>Create agent.yaml…</button></div>
              {/if}
            {/if}
          </div>
        {/if}
      </section>
      {#if layout.panelOpen}
        <!-- A focusable separator is the ARIA splitter pattern. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
        <div
          class="splitter"
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize the side panel"
          aria-valuenow={Math.round(layout.panel * 100)}
          tabindex="0"
          onpointerdown={dragStart}
          onpointermove={drag}
          onpointerup={() => (resizing = false)}
          onpointercancel={() => (resizing = false)}
          ondblclick={() => resizePanel(0.4)}
          onkeydown={dragKey}
        ></div>
        <section class="pane side" aria-label="Side panel" style:flex-basis="{layout.panel * 100}%">
          <div class="tabs" role="tablist">
            {#each tabs as t}
              <button role="tab" aria-selected={tab === t.id} title="{t.label} ({shortcutLabel(t.id, mac)})" onclick={() => showTab(t.id)}>
                {t.label}
                {#if t.id === "preview" && ports.length}
                  <span class="count live">:{ports[0]}{ports.length > 1 ? ` +${ports.length - 1}` : ""}</span>
                {/if}
                {#if t.id === "activity" && blocked.length}
                  <span class="count warn">{blocked.length} blocked</span>
                {/if}
              </button>
            {/each}
          </div>
          {#if tab === "preview"}
            {#if running && session}
              {#key session.id}
                <Preview session={session.id} {covered} onAsk={askForDevServer} />
              {/key}
            {:else}
              <p class="hint">
                {expired
                  ? "The sandbox reached its time limit, so its dev servers stopped."
                  : "When the agent starts a dev server, its page opens here."}
              </p>
            {/if}
          {:else if tab === "activity"}
            {#if session}
              {#key session.id}
                <Activity
                  session={session.id}
                  {repo}
                  profile={profile || null}
                  {blocked}
                  onIgnore={(host) => (ignored = [...ignored, host])}
                  onAllowed={afterSaved}
                  onGithub={github && !github.connected ? () => (githubSheet = "edit") : undefined}
                />
              {/key}
            {:else}
              <p class="hint">Commands, file changes and network requests show up here once the agent starts.</p>
            {/if}
          {:else if view}
            <div class="scroll">
              {#each view.warnings as w}<p class="note">{w}</p>{/each}
              <AccessSummary value={view.value} variant="panel" {signIn} onEdit={openSettings} />
            </div>
          {:else}
            <p class="hint">Open a project with an agent.yaml to see what its sandbox may do.</p>
          {/if}
        </section>
      {/if}
    </main>

    {#if view}
      <StatusBar
        value={view.value}
        blocked={blocked.length}
        {flash}
        onAccess={() => showTab("access")}
        onBlocked={() => showTab("activity")}
        onMachine={() => openSettings("runtime")}
      />
    {/if}
  {/if}
</div>

{#if palette}
  <Palette {commands} onClose={() => (palette = false)} />
{/if}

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
  .banners {
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 0 8px 8px;
  }
  .banner {
    display: flex;
    align-items: center;
    gap: 10px;
    min-height: 36px;
    padding: 4px 6px 4px 12px;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface);
  }
  .banner p {
    flex: 1;
    margin: 4px 0;
    color: var(--fg);
    white-space: pre-line;
    overflow-wrap: anywhere;
  }
  .banner.warn {
    color: var(--warn);
    border-color: var(--warn-border);
    background: var(--warn-soft);
  }
  .banner.bad {
    color: var(--danger);
    border-color: var(--danger);
  }
  main {
    flex: 1;
    min-height: 0;
    display: flex;
    padding: 0 8px;
  }
  /* Without a status bar below, the panes keep the same margin. */
  main:last-child {
    padding-bottom: 8px;
  }
  main.resizing {
    cursor: col-resize;
    user-select: none;
    -webkit-user-select: none;
  }
  .pane {
    display: flex;
    flex-direction: column;
    min-width: 0;
    overflow: hidden;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--surface);
  }
  .terminal {
    flex: 1 1 0;
    background: var(--term-bg);
    color: var(--term-fg);
  }
  .side {
    flex: 0 0 40%;
  }
  .splitter {
    position: relative;
    flex: 0 0 8px;
    cursor: col-resize;
    touch-action: none;
  }
  .splitter::after {
    content: "";
    position: absolute;
    inset: calc(50% - 16px) 3px;
    border-radius: 2px;
    background: var(--field-border);
  }
  .splitter:hover::after,
  .splitter:focus-visible::after,
  .resizing .splitter::after {
    background: var(--accent);
  }
  .splitter:focus-visible {
    outline: 0;
  }
  .empty {
    width: 100%;
    max-width: 480px;
    margin: auto;
    padding: 32px;
    overflow: auto;
  }
  .empty h2 {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0;
    font-size: 17px;
    font-weight: 600;
    color: #f2f3ee;
  }
  .waited {
    font-weight: 400;
    color: var(--term-muted);
  }
  .empty p {
    margin: 8px 0 0;
    line-height: 1.55;
    color: var(--term-muted);
  }
  .empty dl {
    display: grid;
    grid-template-columns: 72px minmax(0, 1fr);
    gap: 8px 12px;
    margin: 18px 0 0;
  }
  .empty dt {
    color: var(--term-muted);
  }
  .empty dd {
    margin: 0;
  }
  .go {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 22px;
  }
  /* The terminal pane is dark in both themes. */
  .go .btn:not(.primary) {
    color: var(--term-fg);
    background: transparent;
  }
  .go .btn:not(.primary):hover {
    background: var(--term-raised);
  }
  .tabs {
    flex: none;
    display: flex;
    gap: 2px;
    padding: 0 8px;
    border-bottom: 1px solid var(--border);
  }
  .tabs button {
    display: flex;
    align-items: center;
    gap: 7px;
    height: 38px;
    margin-bottom: -1px;
    padding: 0 9px;
    border: 0;
    border-bottom: 2px solid transparent;
    background: transparent;
    color: var(--muted);
    font-weight: 500;
    white-space: nowrap;
    cursor: pointer;
  }
  .tabs button:hover {
    color: var(--fg);
  }
  .tabs button[aria-selected="true"] {
    color: var(--fg);
    border-bottom-color: var(--accent);
  }
  .tabs button:focus-visible {
    outline-offset: -3px;
  }
  .count {
    padding: 1px 6px;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 600;
  }
  .count.live {
    color: var(--accent);
    background: var(--accent-soft);
  }
  .count.warn {
    color: var(--warn);
    background: var(--warn-badge);
  }
  .hint {
    max-width: 300px;
    margin: auto;
    padding: 24px;
    text-align: center;
    line-height: 1.55;
    color: var(--muted);
  }
  .scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
  }
  .note {
    margin: 12px 16px 0;
    color: var(--warn);
  }
</style>
