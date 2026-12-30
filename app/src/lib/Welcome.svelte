<script lang="ts">
  // No project open: Open Project…, and the recently opened projects with
  // whether each is running (from the daemon) or has lost its agent.yaml.
  import { backend, type RecentProject } from "./backend";

  let {
    recent,
    openKey,
    onOpen,
    onRecent,
  }: { recent: RecentProject[]; openKey: string; onOpen: () => void; onRecent: (r: RecentProject) => void } = $props();

  let status = $state<Record<string, string>>({});

  $effect(() => {
    const list = recent;
    (async () => {
      const sessions = await backend.sessionsList().catch(() => []);
      const out: Record<string, string> = {};
      for (const r of list) {
        const s = sessions.find((x) => x.spec_path === `${r.repo}/agent.yaml`);
        if (s?.phase === "running") out[r.repo] = "Running";
        else {
          const c = await backend.repoCheck(r.repo).catch(() => null);
          out[r.repo] = !c ? "Not found" : !c.hasSpec ? "No agent.yaml" : s ? "Stopped" : "";
        }
      }
      status = out;
    })();
  });

  const name = (repo: string) => repo.split("/").filter(Boolean).pop() ?? repo;
  const home = (repo: string) => repo.replace(/^\/(Users|home)\/[^/]+/, "~");
</script>

<div class="welcome">
  <div class="col">
    <div class="intro">
      <h1>Open a project</h1>
      <p class="lede">
        Pick a repository folder. Its agent runs in a sandbox on this computer, with only the network access and
        secrets its agent.yaml allows. Nothing starts until you click Start.
      </p>
    </div>
    <div class="actions">
      <button class="btn large primary" onclick={onOpen}>Open Project…<span class="key">{openKey}</span></button>
      <span class="muted hint">or drop a folder on this window</span>
    </div>
    {#if recent.length}
      <section>
        <h2 class="eyebrow">Recent</h2>
        <ul>
          {#each recent as r (r.repo)}
            <li>
              <button onclick={() => onRecent(r)}>
                <span class="names">
                  <span class="name">{name(r.repo)}{r.profile ? ` · ${r.profile}` : ""}</span>
                  <span class="path mono">{home(r.repo)}</span>
                </span>
                <span class="state" class:running={status[r.repo] === "Running"}>{status[r.repo] ?? ""}</span>
              </button>
            </li>
          {/each}
        </ul>
      </section>
    {/if}
  </div>
</div>

<style>
  .welcome {
    height: 100%;
    overflow: auto;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 32px;
  }
  .col {
    width: 100%;
    max-width: 560px;
    display: flex;
    flex-direction: column;
    gap: 28px;
  }
  .intro {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  h1 {
    margin: 0;
    font-size: 28px;
    font-weight: 600;
    letter-spacing: -0.01em;
  }
  .lede {
    font-size: 15px;
    line-height: 1.55;
  }
  .actions {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .key {
    font-size: 12px;
    opacity: 0.85;
  }
  .hint {
    font-size: 13px;
  }
  section {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: 10px;
    background: var(--surface);
    overflow: hidden;
  }
  li + li {
    border-top: 1px solid var(--border-soft);
  }
  li button {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 14px;
    padding: 14px 16px;
    border: 0;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  li button:hover {
    background: var(--sunken);
  }
  .names {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .name {
    font-weight: 500;
  }
  .path {
    font-size: 12px;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    font-size: 12px;
    color: var(--muted);
  }
  .state.running {
    color: var(--accent);
    font-weight: 500;
  }
</style>
