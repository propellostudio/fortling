<script lang="ts" module>
  export interface Command {
    group: string;
    label: string;
    run: () => void;
    key?: string;
  }
</script>

<script lang="ts">
  // Every action and recent project, found by typing.
  import { onMount } from "svelte";
  import Icon from "./Icon.svelte";

  let { commands, onClose }: { commands: Command[]; onClose: () => void } = $props();

  let query = $state("");
  let selected = $state(0);
  let input: HTMLInputElement;
  let list: HTMLDivElement;

  let found = $derived.by(() => {
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    return commands.filter((c) => words.every((w) => `${c.group} ${c.label}`.toLowerCase().includes(w)));
  });

  onMount(() => {
    const before = document.activeElement as HTMLElement | null;
    input.focus();
    return () => before?.focus();
  });

  function run(c: Command | undefined) {
    if (!c) return;
    onClose();
    c.run();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") onClose();
    else if (e.key === "Enter") run(found[selected]);
    else if (e.key === "ArrowDown") selected = Math.min(found.length - 1, selected + 1);
    else if (e.key === "ArrowUp") selected = Math.max(0, selected - 1);
    // Tab stays in the dialog.
    else if (e.key !== "Tab") return;
    e.preventDefault();
    requestAnimationFrame(() => list?.querySelector(".on")?.scrollIntoView({ block: "nearest" }));
  }
</script>

<button class="cover" aria-label="Close" tabindex="-1" onclick={onClose}></button>
<div class="palette" role="dialog" aria-modal="true" aria-label="Commands">
  <div class="box">
    <Icon name="search" />
    <input
      bind:this={input}
      bind:value={query}
      oninput={() => (selected = 0)}
      onkeydown={onKey}
      placeholder="Type a command or a project"
      role="combobox"
      aria-expanded="true"
      aria-controls="commands"
      aria-label="Search commands"
      aria-activedescendant={found.length ? `command-${selected}` : undefined}
    />
  </div>
  <div class="list" id="commands" role="listbox" aria-label="Commands" bind:this={list}>
    {#each found as c, i}
      <button
        id="command-{i}"
        role="option"
        tabindex="-1"
        aria-selected={i === selected}
        class:on={i === selected}
        onpointermove={() => (selected = i)}
        onclick={() => run(c)}
      >
        <span class="group">{c.group}</span>
        <span class="name">{c.label}</span>
        {#if c.key}<kbd>{c.key}</kbd>{/if}
      </button>
    {:else}
      <p class="muted none">No command matches “{query}”.</p>
    {/each}
  </div>
</div>

<style>
  .cover {
    position: fixed;
    inset: 0;
    z-index: 30;
    border: 0;
    background: var(--scrim);
  }
  .palette {
    position: fixed;
    top: 12vh;
    left: 50%;
    transform: translateX(-50%);
    z-index: 31;
    width: min(600px, 100vw - 32px);
    overflow: hidden;
    border: 1px solid var(--field-border);
    border-radius: 12px;
    background: var(--raised);
    box-shadow: var(--shadow);
  }
  .box {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 14px;
    border-bottom: 1px solid var(--border);
    color: var(--muted);
  }
  .box input:not([type="radio"]):not([type="checkbox"]) {
    flex: 1;
    height: 46px;
    padding: 0;
    border: 0;
    outline: 0;
    background: transparent;
    color: var(--fg);
    font-size: 15px;
  }
  .list {
    max-height: min(420px, 60vh);
    overflow: auto;
    padding: 6px;
  }
  .list button {
    display: flex;
    align-items: center;
    gap: 12px;
    width: 100%;
    height: 34px;
    padding: 0 10px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    text-align: left;
    cursor: pointer;
  }
  .list button.on {
    background: var(--hover);
  }
  .group {
    flex: none;
    width: 72px;
    font-size: 12px;
    color: var(--muted);
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .none {
    margin: 0;
    padding: 14px 10px;
  }
</style>
