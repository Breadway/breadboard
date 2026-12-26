<script lang="ts">
  import { store } from "./store.svelte";
  import Filters from "./Filters.svelte";

  const titles: Record<string, string> = { board: "Board", backlog: "Board", roadmap: "Board", reviews: "Reviews", approvals: "Approvals", agents: "Agents", chat: "Chat", inbox: "Inbox", settings: "Settings" };
  const filterable = $derived(store.view === "board");
  const mine = $derived(!!store.me && store.isFiltered("assignees", store.me.id));
  const mineId = $derived(store.me?.id ?? null);
  const high = $derived(store.filters.priorities.length === 2 && store.filters.priorities.includes("high") && store.filters.priorities.includes("urgent"));
  function toggleHigh() {
    const next = !high;
    store.filters.priorities = next ? ["urgent", "high"] : [];
    store.filters.excluded = store.filters.excluded.filter((k) => !k.startsWith("priority:"));
  }
</script>

<div class="bar">
  <h1 class="crumb">{titles[store.view]}</h1>

  {#if filterable}
    <Filters />
    <button class="chip" class:on={mine} aria-pressed={mine} onclick={() => store.toggleMine()}>Mine</button>
    <button class="chip" class:on={high} aria-pressed={high} onclick={toggleHigh}>Urgent + high</button>
    <button class="chip" class:on={store.filters.blocked} aria-pressed={store.filters.blocked} onclick={() => (store.filters.blocked = !store.filters.blocked)}>Blocked</button>
    <button class="chip" class:on={store.filters.claimed === "claimed"} aria-pressed={store.filters.claimed === "claimed"} onclick={() => (store.filters.claimed = store.filters.claimed === "claimed" ? "" : "claimed")}>Claimed</button>
    <button class="chip" class:on={store.filters.has_pr} aria-pressed={store.filters.has_pr} onclick={() => (store.filters.has_pr = !store.filters.has_pr)}>Has PR</button>
  {/if}

  <span class="grow"></span>
  <button class="btn primary" onclick={() => store.openPalette()}>New issue <kbd>C</kbd></button>
</div>
{#if filterable}
  <div class="filterrow">
    <label class="board-search">
      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><path d="M7 12.5a5.5 5.5 0 1 0 0-11 5.5 5.5 0 0 0 0 11zm4-1.5 3.5 3.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
      <input bind:value={store.filters.text} placeholder="Find issue, agent or #PR" aria-label="Search board" />
    </label>
    <span class="results-count">{store.filtered.length} results</span>
    {#if store.hasFilters}<button class="btn ghost sm" onclick={() => store.clearFilters()}>Clear all</button>{/if}
  </div>
{/if}

<style>
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 12px 20px;
    border-bottom: 1px solid var(--line);
    flex-wrap: wrap;
    min-height: 56px;
  }
  .crumb {
    margin: 0 6px 0 0;
    font: 700 19px/1.2 var(--font-display);
    letter-spacing: -0.02em;
    white-space: nowrap;
  }
  .grow {
    flex: 1;
  }
  .bar :global(.chip) {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    height: 28px;
    padding: 0 10px;
    border-radius: 7px;
    border: 1px solid var(--line-2);
    background: none;
    font-size: 12px;
    color: var(--ink-dim);
    white-space: nowrap;
  }
  .bar :global(.chip:hover) {
    color: var(--ink);
    border-color: color-mix(in srgb, var(--ink) 26%, transparent);
  }
  .bar :global(.chip.on) {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 50%, transparent);
    color: var(--accent);
  }

  @media (max-width: 860px) {
    .bar {
      padding: 8px 12px;
      gap: 6px;
      min-height: 50px;
    }
    .crumb {
      font-size: 17px;
    }
    .bar :global(.btn kbd) {
      display: none;
    }
    .bar :global(.chip) {
      height: 26px;
      padding: 0 8px;
      font-size: 11.5px;
    }
  }
</style>
