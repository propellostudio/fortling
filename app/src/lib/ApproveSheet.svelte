<script lang="ts">
  // Changes that widen what the sandbox may do wait for the person (D52, D59).
  import type { Change } from "./backend";

  let {
    changes,
    name,
    busy,
    onApprove,
    onCancel,
  }: { changes: Change[]; name: string; busy: boolean; onApprove: () => void; onCancel: () => void } = $props();

  let catalogOnly = $derived(
    changes.filter((c) => c.direction === "widen").every((c) => c.field.startsWith("agent catalog:")),
  );
  const badge = { widen: "More", tighten: "Less", neutral: "Change" } as const;
</script>

<div class="scrim">
  <div class="sheet" role="dialog" aria-modal="true" aria-labelledby="approve-title">
    <div class="sheet-head head">
      <span class="icon" aria-hidden="true">
        <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="var(--warn)" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 9v4M12 17h.01"></path><path d="M10.3 3.9L2.4 18a2 2 0 001.7 3h15.8a2 2 0 001.7-3L13.7 3.9a2 2 0 00-3.4 0z"></path></svg>
      </span>
      <div class="titles">
        <h1 id="approve-title">
          {catalogOnly ? "An agent catalog update asks to send your credential to a new host" : "agent.yaml asks for more access"}
        </h1>
        <p>Check what the sandbox would be allowed to do before {name} starts.</p>
      </div>
    </div>
    <div class="sheet-body">
      <ul>
        {#each changes as c}
          <li class={c.direction}>
            <span class="badge">{badge[c.direction]}</span>
            <span class="what">
              <span>{c.summary}</span>
              <code>{c.field}</code>
            </span>
          </li>
        {/each}
      </ul>
    </div>
    <div class="sheet-foot">
      <button class="btn large" onclick={onCancel} disabled={busy}>Don't start</button>
      <button class="btn large strong" onclick={onApprove} disabled={busy}>Approve and start</button>
    </div>
  </div>
</div>

<style>
  .sheet {
    max-width: 640px;
  }
  .head {
    flex-direction: row;
    gap: 14px;
  }
  .titles {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .icon {
    flex: none;
    width: 36px;
    height: 36px;
    border-radius: 50%;
    background: var(--warn-badge);
    display: flex;
    align-items: center;
    justify-content: center;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border-soft);
    border-radius: 10px;
    overflow: hidden;
  }
  li {
    display: flex;
    gap: 14px;
    padding: 14px 16px;
    border-bottom: 1px solid var(--border-soft);
  }
  li:last-child {
    border-bottom: 0;
  }
  li.widen {
    background: var(--warn-soft);
  }
  .badge {
    flex: none;
    width: 74px;
    padding-top: 2px;
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
    color: var(--muted);
  }
  li.widen .badge {
    color: var(--warn);
  }
  li.tighten .badge {
    color: var(--accent);
  }
  .what {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .what code {
    font-size: 12px;
    color: var(--muted);
    overflow-wrap: anywhere;
  }
</style>
