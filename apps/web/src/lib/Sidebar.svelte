<script lang="ts">
  import { store, type View } from "./store.svelte";
  import Ring from "./ui/Ring.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import ViewIcon from "./ui/ViewIcon.svelte";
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
        <ViewIcon {v} />{label}
        {#if v === "inbox" && store.unread > 0}<span class="badge">{store.unread > 99 ? "99+" : store.unread}</span>{/if}
      </button>
    {/each}
    </nav>
    <div class="sh">Operate</div>
    <nav class="navgroup" aria-label="Operate">
    {#each OPERATE as { v, label } (v)}
      {#if store.isOwner || v !== "approvals"}
        <button class="nav" class:sel={store.view === v} aria-current={store.view === v ? "page" : undefined} onclick={() => go(v)}>
          <ViewIcon {v} />{label}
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
      <ViewIcon v="settings" />Settings
    </button>
    <div class="row me">
      <Avatar userId={store.me?.id ?? null} />
      <span class="clip">{store.me?.login}</span>
      <span class="grow"></span>
      <button class="tiny ghost out" onclick={() => store.logout()}>Sign out</button>
    </div>
  </div>
</aside>
