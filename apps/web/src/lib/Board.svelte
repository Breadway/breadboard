<script lang="ts">
  import { onMount } from "svelte";
  import { STATUSES, type Status } from "@breadboard/api-client";
  import { bare, isTyping, store, statusName } from "./store.svelte";
  import Card from "./Card.svelte";
  import CycleStrip from "./CycleStrip.svelte";
  import StatusGlyph from "./ui/StatusGlyph.svelte";
  import Icon from "./ui/Icon.svelte";

  const DONE_LIMIT = 20;

  let dragOver = $state<Status | null>(null);
  let col = $state(0);
  let row = $state(0);
  // The keyboard cursor only shows once you've used the keys, and hides
  // again on a mouse click, so it doesn't read as a selection.
  let kbActive = $state(false);
  let board: HTMLDivElement;

  // byStatus() is sorted most-recently-updated first, so this keeps the
  // freshest completions visible. Done otherwise grows without bound since
  // issues never leave it; the full history is still one click away in Backlog.
  const live = $derived(STATUSES.map((s) => store.byStatus(s)));
  let frozen = $state<ReturnType<typeof store.byStatus>[] | null>(null);
  const all = $derived(store.filtersOpen && frozen ? frozen : live);
  $effect(() => {
    if (!store.filtersOpen) frozen = live;
  });
  let allDone = $state(false);
  const columns = $derived(all.map((list, i) => (STATUSES[i] === "done" && !allDone ? list.slice(0, DONE_LIMIT) : list)));
  const points = $derived(all.map((list) => list.reduce((a, i) => a + (i.estimate ?? 0), 0)));

  // A single explicitly selected cycle drives the strip; with several
  // selected, one strip would be misleading, so hide it.
  const stripCycle = $derived(
    store.filters.cycles.length === 0
      ? store.activeCycle
      : store.filters.cycles.length === 1
        ? store.cycles.find((c) => c.id === store.filters.cycles[0])
        : undefined,
  );

  function clamp() {
    col = Math.max(0, Math.min(col, 4));
    const len = columns[col].length;
    row = len === 0 ? 0 : Math.max(0, Math.min(row, len - 1));
  }

  const selected = $derived(columns[col]?.[row]);

  function jump(status: Status) {
    document.getElementById(`lane-${status}`)?.scrollIntoView({ behavior: "smooth", block: "nearest", inline: "start" });
  }

  function drop(e: DragEvent, status: Status) {
    e.preventDefault();
    dragOver = null;
    const key = e.dataTransfer?.getData("text/plain");
    if (key) void store.move(key, status);
  }

  async function moveSelected(delta: number) {
    if (!selected) return;
    const target = Math.max(0, Math.min(col + delta, 4));
    if (target === col) return;
    const key = selected.key;
    await store.move(key, STATUSES[target]);
    col = target;
    row = Math.max(0, columns[target].findIndex((i) => i.key === key));
  }

  onMount(() => {
    const onKey = (e: KeyboardEvent) => {
      // Bare keys only: Ctrl+K, Ctrl+L and friends belong to the browser and
      // the palette, not the board cursor.
      if (e.defaultPrevented || !bare(e) || store.paletteOpen || store.selectedKey || isTyping(e)) return;
      if (e.target instanceof Element && e.target !== document.body &&
          (!board.contains(e.target) || e.target.closest('button, a, [role="button"], select, summary'))) return;
      switch (e.key) {
        case "ArrowLeft":
        case "h": col = Math.max(0, col - 1); row = 0; clamp(); break;
        case "ArrowRight":
        case "l": col = Math.min(4, col + 1); row = 0; clamp(); break;
        case "ArrowUp":
        case "k": row = Math.max(0, row - 1); break;
        case "ArrowDown":
        case "j": row = Math.min(columns[col].length - 1, row + 1); break;
        case "[": void moveSelected(-1); break;
        case "]": void moveSelected(1); break;
        case "Enter":
        case "e":
          if (!selected || (e.key === "Enter" && !kbActive)) return;
          store.selectedKey = selected.key;
          break;
        default: return;
      }
      kbActive = true;
      e.preventDefault();
    };
    const onMouse = () => (kbActive = false);
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onMouse);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("mousedown", onMouse);
    };
  });

  $effect(() => {
    void columns;
    clamp();
  });
</script>

<div class="boardwrap" class:behind-filter={store.filtersOpen}>
  {#if stripCycle}<CycleStrip cycle={stripCycle} />{/if}
  <div class="jump" aria-label="Jump to stage">
    {#each STATUSES as s (s)}<button class="tiny" onclick={() => jump(s)}>{statusName(s)}</button>{/each}
  </div>

  <div class="board" bind:this={board}>
    {#each STATUSES as status, ci (status)}
      {@const issues = columns[ci]}
      <section
        id="lane-{status}"
        style="--c:var(--status-{status})"
        class="lane"
        role="list"
        aria-label={statusName(status)}
        class:over={dragOver === status}
        ondragover={(e) => { e.preventDefault(); dragOver = status; }}
        ondragleave={(e) => { if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node)) dragOver = null; }}
        ondrop={(e) => drop(e, status)}
      >
        <div class="lh">
          <StatusGlyph {status} />
          {statusName(status)}
          <span class="ct">{all[ci].length}</span>
          {#if points[ci]}<span class="ct" style="opacity:.7">{points[ci]} pts</span>{/if}
          <span class="grow"></span>
          <button class="ghost add" title="New issue in {statusName(status)}" aria-label="New issue in {statusName(status)}" onclick={() => store.openPalette(status)}><Icon name="plus" /></button>
        </div>
        <div class="cards">
          {#each issues as issue, ri (issue.id)}
            <div class="card-slot">
              <Card {issue} keyboardSelected={kbActive && ci === col && ri === row} />
            </div>
          {:else}
            <div class="empty">{dragOver === status ? "Drop to move here" : "Nothing here"}</div>
          {/each}
          {#if status === "done" && all[ci].length > DONE_LIMIT}
            <button class="tiny more" onclick={() => (allDone = !allDone)}>
              {allDone ? "Show fewer" : `Show ${all[ci].length - DONE_LIMIT} more`}
            </button>
          {/if}
        </div>
      </section>
    {/each}
  </div>
</div>
