<script lang="ts">
  // What the sandbox may reach and runs on, in one line under the panes.
  import { summarize } from "./access";
  import Icon from "./Icon.svelte";

  let {
    value,
    blocked,
    flash,
    onAccess,
    onBlocked,
    onMachine,
  }: {
    /** The resolved agent.yaml. */
    value: Record<string, unknown>;
    blocked: number;
    /** What Start just did, for a few seconds. */
    flash: string | null;
    onAccess: () => void;
    onBlocked: () => void;
    onMachine: () => void;
  } = $props();

  let s = $derived(summarize(value));
  let open = $derived((value.network as { egress?: { default?: string } } | undefined)?.egress?.default === "allow");
  let machine = $derived(s.machine.replace(/\.$/, ""));
</script>

<footer aria-label="Sandbox status">
  <button title="What the sandbox may reach" onclick={onAccess}>
    <Icon name="network" size={13} />
    {open ? "Open network" : `${s.hosts.length} ${s.hosts.length === 1 ? "host" : "hosts"} allowed`}
  </button>
  {#if blocked}
    <button class="warn" onclick={onBlocked}><Icon name="blocked" size={13} />{blocked} blocked</button>
  {/if}
  <button title="Secrets the sandbox can use but not read" onclick={onAccess}>
    <Icon name="secret" size={13} />{s.secrets.length} {s.secrets.length === 1 ? "secret" : "secrets"} hidden
  </button>
  {#if flash}<span class="flash" role="status">{flash}</span>{/if}
  <span class="spacer"></span>
  <button class="machine" title="Machine settings" onclick={onMachine}>{machine}</button>
</footer>

<style>
  footer {
    flex: none;
    height: 30px;
    display: flex;
    align-items: center;
    gap: 2px;
    padding: 0 8px;
    font-size: 12px;
    color: var(--muted);
  }
  button {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    height: 22px;
    padding: 0 7px;
    border: 0;
    border-radius: 5px;
    background: transparent;
    color: inherit;
    white-space: nowrap;
    cursor: pointer;
  }
  button:hover {
    color: var(--fg);
    background: var(--hover);
  }
  .warn {
    color: var(--warn);
  }
  .machine {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .flash {
    padding-left: 8px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--fg);
  }
  .spacer {
    flex: 1;
  }
</style>
