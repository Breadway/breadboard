<script lang="ts">
  import { STATUSES, type Cycle } from "@breadboard/api-client";
  import { store, statusName } from "./store.svelte";
  import Ring from "./ui/Ring.svelte";

  let { cycle }: { cycle: Cycle } = $props();

  // Cycle-scoped, but still honours every other active filter so the numbers
  // match the cards below.
  const issues = $derived(
    store.issues.filter(
      (i) => i.cycle_id === cycle.id && i.type !== "pr" && store.matches(i, { ignoreCycles: true }),
    ),
  );
  const counts = $derived(STATUSES.map((s) => issues.filter((i) => i.status === s).length));
  const done = $derived(counts[4]);
  const pts = (list: typeof issues) => list.reduce((a, i) => a + (i.estimate ?? 0), 0);
  const ptsDone = $derived(pts(issues.filter((i) => i.status === "done")));
  const ptsAll = $derived(pts(issues));

  const DAY = 86_400_000;
  const daysLeft = $derived.by(() => {
    const end = new Date(cycle.ends_on + "T23:59:59");
    return Math.ceil((end.getTime() - Date.now()) / DAY);
  });
  const fmt = (d: string) => new Date(d + "T12:00:00").toLocaleDateString("en-AU", { day: "numeric", month: "short" });
  const isFilter = $derived(store.isFiltered("cycles", cycle.id));
</script>

<section class="card-box strip" aria-label="Cycle progress">
  <div class="row" style="gap:12px;flex-wrap:nowrap">
    <Ring done={done} total={issues.length} size={34} />
    <div>
      <h2>{cycle.name}</h2>
      <div class="faint">{fmt(cycle.starts_on)} to {fmt(cycle.ends_on)} &middot;
        {#if cycle.closed}closed{:else if daysLeft < 0}{-daysLeft} {-daysLeft === 1 ? "day" : "days"} over{:else}{daysLeft} {daysLeft === 1 ? "day" : "days"} left{/if}
      </div>
    </div>
  </div>
  <div class="grow" style="min-width:220px">
    <div class="bar">
      {#each STATUSES as s, i (s)}
        {#if counts[i]}<i style="flex:{counts[i]};background:var(--status-{s})" title="{counts[i]} {s}"></i>{/if}
      {/each}
    </div>
    <div class="legend">
      {#each STATUSES as s, i (s)}
        <span><span class="dot" style="--c:var(--status-{s})"></span>{statusName(s)} {counts[i]}</span>
      {/each}
      {#if !issues.length}<span>No issues in this cycle yet</span>{/if}
    </div>
  </div>
  <div>
    <div class="big">{done} <small>/ {issues.length}</small></div>
    <div class="faint">{ptsAll ? `${ptsDone} of ${ptsAll} pts done` : "done"}</div>
  </div>
  {#if !isFilter}
    <button class="tiny ghost focus" onclick={() => store.setOnlyFilter("cycles", cycle.id)}>Show only this cycle</button>
  {/if}
</section>
