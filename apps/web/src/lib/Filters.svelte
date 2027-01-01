<script lang="ts">
  import { store } from "./store.svelte";
  import { TITLES, facetCounts, facetOptions, type FacetKey } from "./filterFacets";
  import Icon from "./ui/Icon.svelte";
  import StatusGlyph from "./ui/StatusGlyph.svelte";
  import PriorityGlyph from "./ui/PriorityGlyph.svelte";

  const keys = Object.keys(TITLES) as FacetKey[];

  let open = $state(false);
  let query = $state("");
  let section = $state<FacetKey>("project");
  let dialog: HTMLElement | undefined = $state();
  let trigger: HTMLElement | undefined = $state();

  const q = $derived(query.trim().toLowerCase());
  const options = $derived(Object.fromEntries(keys.map((k) => [k, facetOptions(k)])) as Record<FacetKey, ReturnType<typeof facetOptions>>);
  const counts = $derived(Object.fromEntries(keys.map((k) => [k, options[k].filter((o) => o.included || o.excluded).length])) as Record<FacetKey, number>);
  const total = $derived(store.filterCount);
  const sections = $derived(
    keys
      .filter((k) => q || k === section)
      .map((k) => ({ key: k, rows: options[k].filter((o) => `${TITLES[k]} ${o.label}`.toLowerCase().includes(q)) }))
      .filter((s) => s.rows.length)
      .map((s) => ({ ...s, n: facetCounts(s.key) })),
  );

  const mine = $derived(!!store.me && store.isFiltered("assignees", store.me.id));
  const high = $derived(store.filters.priorities.length === 2 && store.filters.priorities.includes("high") && store.filters.priorities.includes("urgent"));
  function toggleHigh() {
    store.filters.priorities = high ? [] : ["urgent", "high"];
    store.filters.excluded = store.filters.excluded.filter((k) => !k.startsWith("priority:"));
  }

  function close() {
    open = false;
    queueMicrotask(() => trigger?.focus());
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    } else if (e.key === "Tab" && dialog) {
      const nodes = [...dialog.querySelectorAll<HTMLElement>("button:enabled, input")];
      const edge = e.shiftKey ? nodes[0] : nodes[nodes.length - 1];
      if (document.activeElement === edge) {
        e.preventDefault();
        nodes[e.shiftKey ? nodes.length - 1 : 0]?.focus();
      }
    }
  }

  // Freeze the board behind the filter dialog so picking values only updates
  // the dialog instead of re-rendering every card on the board.
  $effect(() => {
    store.filtersOpen = open;
    return () => {
      if (open) store.filtersOpen = false;
    };
  });

  // Claim Escape before App's global handler closes something underneath.
  $effect(() => {
    if (!open) return;
    queueMicrotask(() => dialog?.querySelector("input")?.focus());
    document.addEventListener("keydown", onKey, true);
    return () => document.removeEventListener("keydown", onKey, true);
  });
</script>

<div class="filters">
  <button bind:this={trigger} class="trigger" class:on={total} aria-haspopup="dialog" aria-expanded={open} onclick={() => { query = ""; open = true; }}>
    <Icon name="filter" />Filters{total ? ` · ${total}` : ""}
  </button>
  <button class:on={mine} aria-pressed={mine} onclick={() => store.toggleMine()}>Mine</button>
  <button class:on={high} aria-pressed={high} onclick={toggleHigh}>Urgent + high</button>
  <button class:on={store.filters.blocked} aria-pressed={store.filters.blocked} onclick={() => (store.filters.blocked = !store.filters.blocked)}>Blocked</button>
  <button class:on={store.filters.claimed === "claimed"} aria-pressed={store.filters.claimed === "claimed"} onclick={() => (store.filters.claimed = store.filters.claimed === "claimed" ? "" : "claimed")}>Claimed</button>
  <button class:on={store.filters.has_pr} aria-pressed={store.filters.has_pr} onclick={() => (store.filters.has_pr = !store.filters.has_pr)}>Has PR</button>
</div>

{#if open}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="scrim facets-scrim" onclick={(e) => { if (e.target === e.currentTarget) close(); }}>
    <div class="dialog facets panel" role="dialog" aria-modal="true" aria-label="Filters" bind:this={dialog}>
      <header class="row">
        <h2>Filter board</h2>
        <span class="grow"></span>
        <button class="ghost" aria-label="Close filters" onclick={close}><Icon name="x" /></button>
      </header>
      <label class="board-search">
        <Icon name="search" />
        <input type="search" bind:value={query} placeholder="Find a filter or value…" aria-label="Find a filter" />
      </label>
      <div class="facetgrid">
        <nav aria-label="Filter groups">
          {#each keys as k (k)}
            <button class={k === section && !q ? "on" : "ghost"} onclick={() => { section = k; query = ""; }}>
              {TITLES[k]}{#if counts[k]}<span class="badge">{counts[k]}</span>{/if}
            </button>
          {/each}
        </nav>
        <div class="choices">
          {#each sections as s (s.key)}
            <section>
              <h3>{TITLES[s.key]}</h3>
              {#each s.rows as o (o.value)}
                <div class="option" class:positive={o.included} class:negative={o.excluded}>
                  <button class="ghost opt" aria-pressed={o.included} aria-label="Include {o.label}" onclick={o.include}>
                    {#if s.key === "status"}<StatusGlyph status={o.value as never} />{:else if s.key === "priority"}<PriorityGlyph priority={o.value as never} />{/if}
                    <span class="clip" title={o.label}>{o.label}</span>
                    <span class="grow"></span>
                    <span class="meta">{s.n.get(o.value) ?? 0}</span>
                  </button>
                  {#if o.exclude}
                    <button class="tiny ghost exclude" aria-pressed={o.excluded} aria-label="{o.excluded ? "Remove" : "Exclude"} {o.label}" onclick={o.exclude}>
                      {o.included ? "✓ Included" : o.excluded ? "Excluded" : "Exclude"}
                    </button>
                  {/if}
                </div>
              {/each}
            </section>
          {:else}
            <p class="empty">No matching filters</p>
          {/each}
        </div>
      </div>
      <small>Choose any value in a group. Different groups narrow the results together.</small>
      <footer class="row">
        <button class="ghost clear" disabled={!store.hasFilters} onclick={() => store.clearFilters()}>Clear all</button>
        <span class="grow"></span>
        <button class="primary" onclick={close}>Show {store.filtered.length} results</button>
      </footer>
    </div>
  </div>
{/if}
