<script lang="ts">
  import { store } from "./store.svelte";
  import Filters from "./Filters.svelte";
  import Icon from "./ui/Icon.svelte";
  import ViewIcon from "./ui/ViewIcon.svelte";
  import { filterChips } from "./filterFacets";

  const titles: Record<string, string> = { board: "Board", backlog: "Board", roadmap: "Board", reviews: "Reviews", approvals: "Approvals", agents: "Agents", chat: "Chat", inbox: "Inbox", settings: "Settings" };
  const filterable = $derived(store.view === "board");
  const chips = $derived(filterChips());
</script>

<div class="top">
  <h1>{titles[store.view]}</h1>

  {#if filterable}
    <div class="top-tools">
      <Filters />
    </div>
  {/if}

  <span class="grow"></span>
  <button class="primary" onclick={() => store.openPalette()}><Icon name="plus" />New issue <kbd>C</kbd></button>
  <button class="ghost gear" class:on={store.view === "settings"} aria-label="Settings" onclick={() => { store.view = "settings"; store.updateChatUrl(null); }}><ViewIcon v="settings" size={20} /></button>
</div>
{#if filterable}
  <div class="filterrow">
    <label class="board-search">
      <Icon name="search" />
      <input id="board-query" type="search" bind:value={store.filters.text} placeholder="Find issue, agent or #PR" aria-label="Search board" onkeydown={(e) => { if (e.key === "Escape") { store.filters.text = ""; e.currentTarget.blur(); } }} />
    </label>
    <div class="chosen active" aria-label="Active filters">
      {#each chips as chip (chip.id)}
        <button class="tiny chip" class:danger={chip.not} onclick={chip.remove} title="Remove {chip.label}">{chip.label}<Icon name="x" size={11} /></button>
      {/each}
    </div>
    <span class="meta results-count" aria-live="polite">{store.filtered.length} results</span>
    {#if store.hasFilters}<button class="tiny ghost clear-all" onclick={() => store.clearFilters()}>Clear all</button>{/if}
  </div>
{/if}

<style>
  .gear {
    display: none;
  }
  @media (max-width: 860px) {
    .gear {
      display: inline-grid;
      place-items: center;
      width: 40px;
      height: 40px;
      padding: 0;
      flex: none;
    }
    .gear.on {
      color: var(--accent);
    }
  }
</style>
