<script lang="ts">
  // What the sandbox gets, in plain words (lib/access.ts). `list`: the
  // agent.yaml review sheet; `cards`: the Access tab.
  import { summarize } from "./access";

  let {
    value,
    variant,
    signIn = null,
  }: { value: Record<string, unknown>; variant: "list" | "cards"; signIn?: string | null } = $props();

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
  <div class="cards">
    <section>
      <h3 class="eyebrow">Files</h3>
      <p>{s.files}</p>
      {#if s.readonlyPaths.length}<p class="sub mono">{s.readonlyPaths.join("\n")}</p>{/if}
    </section>
    <section>
      <h3 class="eyebrow">Network</h3>
      <p>{s.network}{s.localNetwork ? " Local network reachable." : ""}</p>
      {#if s.hosts.length}<p class="sub mono">{s.hosts.join("\n")}</p>{/if}
    </section>
    <section>
      <h3 class="eyebrow">Sign-in and secrets</h3>
      {#if signIn}<p>{signIn}</p>{/if}
      <p class:sub={!!signIn}>{secrets}</p>
    </section>
    <section>
      <h3 class="eyebrow">Machine</h3>
      <p>{s.machine}</p>
      <p class="sub">{s.previews}</p>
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
  .cards {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    gap: 16px;
  }
  .cards section {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding: 14px;
    border: 1px solid var(--border-soft);
    border-radius: 10px;
  }
  .cards p {
    margin: 0;
    font-size: 14px;
    line-height: 1.45;
  }
  .cards p.sub {
    font-size: 12px;
  }
</style>
