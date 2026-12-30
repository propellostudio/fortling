<script lang="ts">
  // What the sandbox gets, in plain words (lib/access.ts). `list`: the
  // agent.yaml review sheet; `panel`: the Access tab, with a link to each
  // part's settings.
  import { summarize } from "./access";
  import Icon, { type IconName } from "./Icon.svelte";

  let {
    value,
    variant,
    signIn = null,
    onEdit = () => {},
  }: {
    value: Record<string, unknown>;
    variant: "list" | "panel";
    signIn?: string | null;
    onEdit?: (section: string) => void;
  } = $props();

  let s = $derived(summarize(value));
  let secrets = $derived(
    s.secrets.length
      ? s.secrets.map((x) => `${x.name}${x.hosts.length ? `, sent only to ${x.hosts.join(", ")}` : ""}`).join("; ") + "."
      : "None. The sandbox sees placeholders, never real values.",
  );
</script>

{#if variant === "list"}
  <dl class="list">
    <dt>Files</dt>
    <dd>{s.files}{#if s.readonlyPaths.length}<span class="sub mono">{s.readonlyPaths.join(", ")}</span>{/if}</dd>
    <dt>Network</dt>
    <dd>
      {s.network}{s.localNetwork ? " Your local network is reachable." : ""}
      {#if s.hosts.length}<span class="sub mono">{s.hosts.join(", ")}</span>{/if}
    </dd>
    <dt>Secrets</dt>
    <dd>{secrets}</dd>
    <dt>Machine</dt>
    <dd>{s.machine}</dd>
    <dt>Previews</dt>
    <dd>{s.previews}</dd>
  </dl>
{:else}
  {#snippet head(icon: IconName, title: string, section: string)}
    <div class="head">
      <Icon name={icon} />
      <h3>{title}</h3>
      <button class="linkbtn" aria-label="Edit {title}" onclick={() => onEdit(section)}>Edit</button>
    </div>
  {/snippet}
  <div class="panel">
    <section>
      {@render head("network", "Network", "network")}
      <p>{s.network}{s.localNetwork ? " Your local network is reachable." : ""}</p>
      {#if s.hosts.length}<ul>{#each s.hosts as h}<li class="mono">{h}</li>{/each}</ul>{/if}
    </section>
    <section>
      {@render head("secret", "Sign-in and secrets", "secrets")}
      {#if signIn}<p>{signIn}</p>{/if}
      {#each s.secrets as x}
        <p class="secret">
          <span class="mono">{x.name}</span>
          <span class="muted">{x.hosts.length ? `sent only to ${x.hosts.join(", ")}` : "sent to no host"}</span>
        </p>
      {/each}
      <p class="muted">The sandbox sees placeholders, never the real values.</p>
    </section>
    <section>
      {@render head("file", "Files", "workspace")}
      <p>{s.files}</p>
      {#if s.readonlyPaths.length}<ul>{#each s.readonlyPaths as path}<li class="mono">{path}</li>{/each}</ul>{/if}
    </section>
    <section>
      {@render head("machine", "Machine", "runtime")}
      <p>{s.machine}</p>
      <p class="muted">{s.previews}</p>
    </section>
  </div>
{/if}

<style>
  .list {
    margin: 0;
    display: grid;
    grid-template-columns: 96px minmax(0, 1fr);
    row-gap: 12px;
    column-gap: 16px;
    font-size: 14px;
    line-height: 1.45;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
  }
  .sub {
    display: block;
    margin-top: 2px;
    font-size: 12px;
    color: var(--muted);
    white-space: pre-line;
    overflow-wrap: anywhere;
  }
  .panel section {
    padding: 16px;
    border-bottom: 1px solid var(--border-soft);
  }
  .panel section:last-child {
    border-bottom: 0;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
    color: var(--muted);
  }
  h3 {
    flex: 1;
    margin: 0;
    font-size: 13px;
    font-weight: 600;
    color: var(--fg);
  }
  .panel p {
    margin: 6px 0 0 24px;
    font-size: 13px;
    line-height: 1.5;
  }
  .panel ul {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 10px 0 0 24px;
    padding: 0;
    list-style: none;
  }
  .panel li {
    padding: 2px 8px;
    border-radius: 5px;
    background: var(--hover);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .panel .secret {
    display: flex;
    flex-wrap: wrap;
    gap: 2px 10px;
  }
</style>
