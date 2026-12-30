<script lang="ts">
  import { onMount } from "svelte";
  import { fly } from "svelte/transition";
  import { bare, isTyping, store, type View } from "./lib/store.svelte";
  import Sidebar from "./lib/Sidebar.svelte";
  import TopBar from "./lib/TopBar.svelte";
  import Board from "./lib/Board.svelte";
  import Approvals from "./lib/Approvals.svelte";
  import Reviews from "./lib/Reviews.svelte";
  import Agents from "./lib/Agents.svelte";
  import Chat from "./lib/Chat.svelte";
  import Inbox from "./lib/Inbox.svelte";
  import Settings from "./lib/Settings.svelte";
  import Invite, { isInvitePath } from "./lib/Invite.svelte";
  import IssueDrawer from "./lib/IssueDrawer.svelte";
  import CommandPalette from "./lib/CommandPalette.svelte";
  import ReleaseHandoff from "./lib/ReleaseHandoff.svelte";
  import ViewIcon from "./lib/ui/ViewIcon.svelte";
  import { closeOpenMenu } from "./lib/ui/Menu.svelte";

  let devLoginName = $state("riley");
  // /invite#<secret> takes over the page until the person joins or leaves.
  let inviting = $state(isInvitePath());

  // A cold load of /chat?dm=<agent> opens that DM. The SPA fallback serves
  // index.html for the path, so this runs before the first paint of a view.
  function applyPathRoute() {
    if (/(^|\/)settings\/?$/.test(location.pathname)) {
      store.view = "settings";
      return;
    }
    if (!/(^|\/)chat\/?$/.test(location.pathname)) return;
    const dm = new URLSearchParams(location.search).get("dm")?.trim();
    store.view = "chat";
    if (dm) store.chatDm = dm;
  }

  // #new (the desktop shell's quick-add hotkey) opens the palette; #KEY
  // (from "Copy link") opens that issue once the board has loaded. Both the
  // key and the open-effect are reactive: a cold load can finish auth and
  // issues long after onHash runs, and a runtime hashchange must switch the
  // drawer. The issue hash is left in the URL so a reload reopens the issue.
  // Project keys may contain digits (BB-200's fixture does), so accept them.
  let pendingKey = $state<string | null>(null);
  function onHash() {
    if (inviting) return;
    const h = decodeURIComponent(location.hash.slice(1));
    if (!h) return;
    if (h === "new") {
      store.paletteOpen = true;
      history.replaceState(null, "", location.pathname + location.search);
    } else if (/^[A-Za-z][A-Za-z0-9]*-\d+$/.test(h)) {
      pendingKey = h.toUpperCase();
    }
  }
  $effect(() => {
    if (!pendingKey || store.auth !== "in") return;
    if (!store.issueByKey(pendingKey)) return;
    store.selectedKey = pendingKey;
    pendingKey = null;
  });

  onMount(() => {
    applyPathRoute();
    void store.init();
    onHash();
    window.addEventListener("hashchange", onHash);

    const onKey = (e: KeyboardEvent) => {
      if (store.auth !== "in") return;
      if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "k") {
        e.preventDefault();
        store.paletteOpen = !store.paletteOpen;
        return;
      }
      // Esc closes the top layer only: palette (handled in the palette), then
      // an open menu, then a focused field, then the issue panel.
      if (e.key === "Escape") {
        if (store.paletteOpen) {
          store.paletteOpen = false;
          return;
        }
        if (closeOpenMenu()) return;
        if (isTyping(e)) {
          (e.target as HTMLElement).blur();
          return;
        }
        if (store.selectedKey) store.selectedKey = null;
        return;
      }
      if (e.key === "/" && bare(e) && !isTyping(e) && !store.paletteOpen && !store.selectedKey && store.view === "board") {
        const input = document.getElementById("board-query") as HTMLInputElement | null;
        if (input) { e.preventDefault(); input.focus(); input.select(); }
        return;
      }
      // Bare C only, so Ctrl+C still copies.
      if (e.key === "c" && bare(e) && !store.paletteOpen && !isTyping(e)) {
        e.preventDefault();
        store.openPalette();
      }
    };
    window.addEventListener("keydown", onKey);
    const calm = window.matchMedia("(prefers-reduced-motion: reduce)");
    const ripple = (e: PointerEvent) => {
      if (calm.matches) return;
      const b = (e.target as HTMLElement | null)?.closest?.("button");
      if (!b || b.matches(".card,.nav")) return;
      const r = b.getBoundingClientRect();
      if (!r.width) return;
      const size = Math.max(r.width, r.height) * 2;
      const host = document.createElement("span");
      host.className = "ripples";
      Object.assign(host.style, { left: r.left + "px", top: r.top + "px", width: r.width + "px", height: r.height + "px", borderRadius: getComputedStyle(b).borderRadius });
      const dot = document.createElement("span");
      dot.className = "ripple";
      Object.assign(dot.style, { width: size + "px", height: size + "px", left: e.clientX - r.left - size / 2 + "px", top: e.clientY - r.top - size / 2 + "px" });
      host.append(dot);
      document.body.append(host);
      dot.animate([{ transform: "scale(0)", opacity: 0.22 }, { transform: "scale(1)", opacity: 0 }], { duration: 520, easing: "cubic-bezier(.2,.8,.2,1)" }).finished.finally(() => host.remove());
    };
    window.addEventListener("pointerdown", ripple);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("hashchange", onHash);
      window.removeEventListener("pointerdown", ripple);
    };
  });

  const tabs: { v: View; label: string }[] = [
    { v: "board", label: "Board" },
    { v: "reviews", label: "Reviews" },
    { v: "approvals", label: "Approvals" },
    { v: "agents", label: "Agents" },
    { v: "chat", label: "Chat" },
    { v: "inbox", label: "Inbox" },
  ];
</script>

<svelte:head><title>{store.unread ? `(${store.unread}) ` : ""}breadboard</title></svelte:head>

{#snippet logo(size: number)}
  <svg viewBox="0 0 24 24" width={size} height={size} aria-hidden="true">
    <path d="M4.5 10.2C2.6 9.4 2.4 5 6.6 4.1 9 3.6 10.5 4 12 4s3-.4 5.4.1c4.2.9 4 5.3 2.1 6.1V19a1.6 1.6 0 0 1-1.6 1.6H6.1A1.6 1.6 0 0 1 4.5 19z" fill="var(--accent)" />
    <path d="M7.5 10.6v7.4M12 10.6v7.4M16.5 10.6v7.4M5.6 14.3h12.8" stroke="var(--on-accent)" stroke-width="1.5" stroke-linecap="round" opacity=".55" />
  </svg>
{/snippet}

{#if store.auth === "loading"}
  <div class="splash">
    {@render logo(40)}
    <p class="dim">Connecting…</p>
  </div>
{:else if store.auth === "error"}
  <div class="splash">
    {@render logo(40)}
    <h1>Can't reach breadboard</h1>
    <p class="dim">{store.authError}. Retrying on its own; you can also try now.</p>
    <button class="btn primary" onclick={() => store.retryNow()}>Retry now</button>
  </div>
{:else if inviting}
  <Invite onDone={() => (inviting = false)} />
{:else if store.auth === "out"}
  <div class="splash signin">
    <div class="glow" aria-hidden="true"></div>
    {@render logo(52)}
    <h1>breadboard</h1>
    <p class="dim">Plan together. Issues sync both ways with GitHub and git.breadway.dev.</p>
    {#if store.githubLoginAllowed}
      <a class="btn github big" href="/auth/github/login">
        <svg viewBox="0 0 24 24" width="17" height="17" aria-hidden="true"><path fill="currentColor" d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.28-.01-1.02-.02-2-3.2.7-3.88-1.54-3.88-1.54-.52-1.33-1.28-1.68-1.28-1.68-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.77 2.7 1.26 3.36.96.1-.75.4-1.26.73-1.55-2.55-.29-5.24-1.28-5.24-5.69 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.1 11.1 0 0 1 5.8 0c2.2-1.49 3.17-1.18 3.17-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.42-2.69 5.39-5.25 5.68.41.36.78 1.06.78 2.14 0 1.55-.01 2.8-.01 3.18 0 .31.21.68.8.56A11.5 11.5 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5z"/></svg>
        Continue with GitHub
      </a>
    {/if}
    {#if store.githubLoginAllowed && store.forgejoLoginAllowed}
      <div class="or"><span>or</span></div>
    {/if}
    {#if store.forgejoLoginAllowed}
      <a class="btn big" class:primary={!store.githubLoginAllowed} href="/auth/login">
        Sign in with git.breadway.dev
      </a>
    {/if}
    {#if store.isDev || store.devLoginAllowed}
      <div class="dev">
        <span class="dim">Dev login</span>
        <input class="field" bind:value={devLoginName} aria-label="Dev login name" />
        <button class="btn" onclick={() => store.devLogin(devLoginName)}>Sign in</button>
      </div>
    {/if}
  </div>
{:else}
  <div class="app">
    <Sidebar />
    <main class="main">
      <TopBar />
      {#if store.incompleteOffset !== null}
        <div role="status">Some issues could not load. Counts are incomplete.
          <button class="btn" onclick={() => store.retryIssues()}>Retry loading issues</button>
        </div>
      {/if}
      <div class="view">
        {#if store.view === "board"}
          <Board />
        {:else if store.view === "reviews"}
          <Reviews />
        {:else if store.view === "approvals"}
          <Approvals />
        {:else if store.view === "agents"}
          <Agents />
        {:else if store.view === "chat"}
          <Chat />
        {:else if store.view === "inbox"}
          <Inbox />
        {:else}
          <Settings />
        {/if}
      </div>
      <nav class="tabbar" aria-label="Views">
        {#each tabs as t (t.v)}
          {#if store.isOwner || t.v !== "approvals"}
            <button
              class:on={store.view === t.v}
              aria-current={store.view === t.v ? "page" : undefined}
              onclick={() => {
                store.view = t.v;
                if (t.v !== "chat") store.updateChatUrl(null);
              }}
            >
              <ViewIcon v={t.v} size={19} />
              <span>{t.label}</span>
              {#if t.v === "approvals" && store.approvalUnread}<span class="pill">{store.approvalUnread}</span>{/if}
              {#if t.v === "inbox" && store.unread}<span class="dot"></span>{/if}
              {#if t.v === "chat" && store.chatUnread}<span class="pill">{store.chatUnread > 99 ? "99+" : store.chatUnread}</span>{/if}
              {#if t.v === "agents" && store.activeAgents}<span class="pill live">{store.activeAgents}</span>{/if}
            </button>
          {/if}
        {/each}
      </nav>
    </main>
  </div>

  <IssueDrawer />
  <CommandPalette />
  <ReleaseHandoff />

  {#if store.toast}
    {#key store.toast.id}
      <div class="toast" class:err={store.toast.kind === "error"} role="status" transition:fly={{ y: 12, duration: 200 }}>
        <i></i>
        <span>{store.toast.msg}</span>
        {#if store.toast.undo}
          <button
            onclick={() => {
              const u = store.toast?.undo;
              store.toast = null;
              u?.();
            }}>Undo</button>
        {/if}
      </div>
    {/key}
  {/if}
{/if}

<style>
  .tabbar {
    display: none;
  }

  .splash {
    position: relative;
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    padding: 24px;
    text-align: center;
    overflow: hidden;
  }
  .splash h1 {
    margin: 4px 0 0;
    font: 800 30px/1.1 var(--font-display);
    letter-spacing: -0.03em;
  }
  .signin h1 {
    font-size: 44px;
  }
  .splash p {
    margin: 0;
    max-width: 44ch;
  }
  .glow {
    position: absolute;
    inset: auto 0 -40%;
    height: 80%;
    background: radial-gradient(50% 50% at 50% 50%, color-mix(in srgb, var(--accent) 18%, transparent), transparent 70%);
    pointer-events: none;
  }
  .big {
    height: 40px;
    padding: 0 18px;
    font-size: 14px;
    margin-top: 10px;
    text-decoration: none;
    justify-content: center;
    min-width: 300px;
  }
  .signin .github {
    background: #f2f2f0;
    border-color: #f2f2f0;
    color: #16130f;
    font-weight: 600;
  }
  .signin .or {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 300px;
    color: var(--ink-3);
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.08em;
    margin-top: 2px;
  }
  .signin .or::before,
  .signin .or::after {
    content: "";
    height: 1px;
    flex: 1;
    background: var(--line);
  }
  .dev {
    margin-top: 24px;
    display: flex;
    gap: 6px;
    align-items: center;
    font-size: 12px;
  }
  .dim {
    color: var(--ink-dim);
  }

  .toast {
    position: fixed;
    left: 50%;
    bottom: 22px;
    translate: -50% 0;
    z-index: 60;
    display: flex;
    align-items: center;
    gap: 10px;
    max-width: calc(100vw - 32px);
    padding: 9px 12px 9px 11px;
    border-radius: 10px;
    background: var(--raise);
    border: 1px solid var(--line-2);
    box-shadow: var(--shadow-pop);
    font-size: 13px;
  }
  .toast i {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    flex: none;
    background: var(--ok);
  }
  .toast.err {
    border-color: color-mix(in srgb, var(--danger) 50%, transparent);
  }
  .toast.err i {
    background: var(--danger);
  }
  .toast button {
    border: 0;
    background: none;
    color: var(--accent);
    font-weight: 600;
    font-size: 12.5px;
    padding: 0 0 0 4px;
  }

  @media (max-width: 860px) {
    .app {
      grid-template-columns: minmax(0, 1fr);
    }
    .app :global(.side) {
      display: none;
    }
    .tabbar {
      display: flex;
      justify-content: stretch;
      gap: 1px;
      /* BB-416: six icons with labels fit a 320px phone. Settings is the gear
         in the top bar. */
      overflow-x: auto;
      scrollbar-width: thin;
      border-top: 1px solid var(--line);
      background: var(--sunk);
      padding: 4px 4px calc(6px + env(safe-area-inset-bottom, 0px));
    }
    .tabbar::-webkit-scrollbar {
      height: 2px;
    }
    .tabbar::-webkit-scrollbar-thumb {
      background: var(--line-2);
      border-radius: 99px;
    }
    .tabbar button {
      position: relative;
      flex: 1 1 0;
      min-width: 0;
      min-height: 50px;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: 4px;
      border: 0;
      background: none;
      padding: 5px 0;
      font-size: 10px;
      line-height: 1.1;
      color: var(--ink-dim);
      white-space: nowrap;
    }
    .tabbar button.on {
      color: var(--accent);
    }
    .tabbar .dot,
    .tabbar .pill {
      position: absolute;
      top: 3px;
      left: calc(50% + 5px);
      border-radius: 99px;
      background: var(--accent);
    }
    .tabbar .dot {
      width: 8px;
      height: 8px;
    }
    .tabbar .pill {
      min-width: 16px;
      height: 16px;
      padding: 0 4px;
      color: var(--on-accent);
      font: 600 10px/16px var(--font-mono);
      text-align: center;
    }
    .tabbar .pill.live {
      background: var(--ok);
      color: #0c0f0c;
    }
    .toast {
      bottom: 70px;
    }
  }
</style>
