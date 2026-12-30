<script lang="ts">
  import { store, type View } from "./store.svelte";
  import Ring from "./ui/Ring.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import { projectColor } from "./ui/colors";

  const PLAN: { v: View; label: string }[] = [[ "board", "Board" ], ["inbox", "Inbox"]].map(([v,label]) => ({v: v as View,label}));
  const OPERATE: { v: View; label: string }[] = [[ "reviews", "Reviews" ], ["approvals", "Approvals"], ["agents", "Agents"], ["chat", "Chat"]].map(([v,label]) => ({v: v as View,label}));
  const CLOSED_SHOWN = 2;
  const cycles = $derived.by(() => {
    const open = store.cycles.filter((c) => !c.closed).sort((a, b) => a.starts_on.localeCompare(b.starts_on));
    const closed = store.cycles.filter((c) => c.closed).sort((a, b) => b.ends_on.localeCompare(a.ends_on)).slice(0, CLOSED_SHOWN);
    return [...open, ...closed];
  });
  const cycleStats = $derived.by(() => {
    const m = new Map<number, { done: number; total: number }>();
    for (const i of store.issues) { if (!i.cycle_id || i.type === "pr") continue; const s = m.get(i.cycle_id) ?? { done: 0, total: 0 }; s.total++; if (i.status === "done") s.done++; m.set(i.cycle_id, s); }
    return m;
  });
  const openCounts = $derived.by(() => { const m = new Map<number, number>(); for (const i of store.issues) { if (i.status === "done" || i.type === "pr") continue; m.set(i.project_id, (m.get(i.project_id) ?? 0) + 1); } return m; });
  const reviewCount = $derived(store.issues.filter((i) => i.status === "review" && i.type !== "pr").length);
  const projects = $derived(store.projects.filter((p) => !p.archived));
  function go(v: View) { store.view = v; if (v !== "chat") store.updateChatUrl(null); document.body.classList.remove("nav-open"); }
  function pickCycle(id: number) { store.toggleFilter("cycles", id); if (store.view !== "board") store.view = "board"; }
  function pickProject(key: string) { store.toggleFilter("projects", key); if (store.view !== "board") store.view = "board"; }
</script>

{#snippet icon(v: View)}
  <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
    {#if v === "board"}
      <rect x="1.5" y="2" width="3.6" height="12" rx="1" fill="currentColor" />
      <rect x="6.2" y="2" width="3.6" height="8" rx="1" fill="currentColor" opacity=".7" />
      <rect x="10.9" y="2" width="3.6" height="10" rx="1" fill="currentColor" opacity=".45" />
    {:else if v === "reviews"}
      <path d="M1.5 8S4 3.5 8 3.5 14.5 8 14.5 8 12 12.5 8 12.5 1.5 8 1.5 8Z" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="8" cy="8" r="2" fill="currentColor"/>{:else if v === "approvals"}
      <path d="M2 8.6 6 12.5 14 3.5" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" />
    {:else if v === "inbox"}
      <path d="M2 9.5 3.8 3h8.4L14 9.5V13H2zM2 9.5h3.5l1 1.7h3l1-1.7H14" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
    {:else if v === "chat"}
      <path d="M2.2 3.4h11.6a1 1 0 0 1 1 1v6.2a1 1 0 0 1-1 1H7l-3.4 2.6v-2.6H2.2a1 1 0 0 1-1-1V4.4a1 1 0 0 1 1-1z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round" />
    {:else if v === "agents"}
      <circle cx="5.5" cy="5" r="2.3" fill="none" stroke="currentColor" stroke-width="1.4" /><circle cx="11" cy="6" r="1.8" fill="none" stroke="currentColor" stroke-width="1.3" opacity=".65" /><path d="M1.5 13.5c0-2.2 1.8-3.5 4-3.5s4 1.3 4 3.5M10 13.5c.2-1.8 1.5-2.8 3-2.8 1 0 1.9.4 2.4 1.2" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" />
    {:else if v === "settings"}
      <g transform="scale(0.6667)">
        <path fill="currentColor" d="M19.14 12.94c.04-.3.06-.61.06-.94 0-.32-.02-.64-.07-.94l2.03-1.58a.49.49 0 0 0 .12-.61l-1.92-3.32a.49.49 0 0 0-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54a.48.48 0 0 0-.48-.41h-3.84a.48.48 0 0 0-.48.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96a.49.49 0 0 0-.59.22L2.74 8.87c-.12.21-.08.47.12.61l2.03 1.58c-.05.3-.09.63-.09.94s.02.64.07.94l-2.03 1.58a.49.49 0 0 0-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.48-.41l.36-2.54c.59-.24 1.13-.57 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32a.49.49 0 0 0-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6-1.62 3.6-3.6 3.6z" />
      </g>
    {/if}
  </svg>
{/snippet}

<aside class="side" aria-label="Navigation">
  <div class="brand">
    <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true">
      <path d="M4.5 10.2C2.6 9.4 2.4 5 6.6 4.1 9 3.6 10.5 4 12 4s3-.4 5.4.1c4.2.9 4 5.3 2.1 6.1V19a1.6 1.6 0 0 1-1.6 1.6H6.1A1.6 1.6 0 0 1 4.5 19z" fill="var(--accent)" />
      <path d="M7.5 10.6v7.4M12 10.6v7.4M16.5 10.6v7.4M5.6 14.3h12.8" stroke="var(--on-accent)" stroke-width="1.5" stroke-linecap="round" opacity=".55" />
    </svg>
    breadboard
    <span class="live" title={store.connected ? "Live: changes appear as they happen" : "Reconnecting to the live stream"}>
      <span class="dot" style="--c:{store.connected ? "var(--ok)" : "var(--faint)"}"></span>{store.connected ? "live" : "offline"}
    </span>
  </div>
  <button class="find" onclick={() => store.openPalette()}>
    <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true"><path fill="none" stroke="currentColor" stroke-width="1.6" d="M7 12.5a5.5 5.5 0 1 0 0-11 5.5 5.5 0 0 0 0 11zm4-1.5 3.5 3.5" /></svg>
    Search or create<span class="grow"></span><kbd>Ctrl K</kbd>
  </button>
  <div class="side-scroll">
    <div class="sh">Plan</div>
    <nav class="navgroup" aria-label="Plan">
    {#each PLAN as { v, label } (v)}
      <button class="nav" class:sel={store.view === v} aria-current={store.view === v ? "page" : undefined} onclick={() => go(v)}>
        {@render icon(v)}{label}
        {#if v === "inbox" && store.unread > 0}<span class="badge">{store.unread > 99 ? "99+" : store.unread}</span>{/if}
      </button>
    {/each}
    </nav>
    <div class="sh">Operate</div>
    <nav class="navgroup" aria-label="Operate">
    {#each OPERATE as { v, label } (v)}
      {#if store.isOwner || v !== "approvals"}
        <button class="nav" class:sel={store.view === v} aria-current={store.view === v ? "page" : undefined} onclick={() => go(v)}>
          {@render icon(v)}{label}
          {#if v === "reviews" && reviewCount > 0}<span class="badge">{reviewCount}</span>{/if}
          {#if v === "agents" && store.activeAgents > 0}<span class="badge g">{store.activeAgents}</span>{/if}
          {#if v === "chat" && store.chatUnread > 0}<span class="badge">{store.chatUnread > 99 ? "99+" : store.chatUnread}</span>{/if}
          {#if v === "approvals" && store.approvalUnread > 0}<span class="badge">{store.approvalUnread > 99 ? "99+" : store.approvalUnread}</span>{/if}
        </button>
      {/if}
    {/each}
    </nav>
    {#if cycles.length}
      <div class="sh">Cycles</div>
      {#each cycles as c (c.id)}
        {@const s = cycleStats.get(c.id) ?? { done: 0, total: 0 }}
        <button class="nav" class:sel={store.isFiltered("cycles", c.id)} class:closed={c.closed} onclick={() => pickCycle(c.id)} title="{c.starts_on} → {c.ends_on}">
          <Ring done={s.done} total={s.total} size={15} />
          <span class="clip">{c.name}</span>
          <span class="n">{c.closed ? "closed" : `${s.done}/${s.total}`}</span>
        </button>
      {/each}
    {/if}
    <div class="sh">Projects</div>
    {#each projects as p (p.id)}
      <button class="nav" class:sel={store.isFiltered("projects", p.key)} onclick={() => pickProject(p.key)} title={p.forgejo_repo ?? "Planning project, not synced"}>
        <span class="pj" style="--c:{projectColor(p.key)}">{p.key[0]}</span>
        <span class="clip">{p.name}</span>
        <span class="n">{openCounts.get(p.id) ?? 0}</span>
      </button>
    {/each}
  </div>
  <div class="side-foot">
    <button class="nav" class:sel={store.view === "settings"} aria-current={store.view === "settings" ? "page" : undefined} onclick={() => go("settings")}>
      {@render icon("settings")}Settings
    </button>
    <div class="row me">
      <Avatar userId={store.me?.id ?? null} />
      <span class="clip">{store.me?.login}</span>
      <span class="grow"></span>
      <button class="tiny ghost out" onclick={() => store.logout()}>Sign out</button>
    </div>
  </div>
</aside>
