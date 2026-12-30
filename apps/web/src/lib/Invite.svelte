<script lang="ts" module>
  // The secret is in the URL fragment, which is lost on the way through GitHub,
  // so it waits in this tab's session storage until the person comes back.
  // Coming back never joins by itself: they see the account and press Join.
  const TOKEN = "breadboard.invite";

  export function isInvitePath(): boolean {
    return /(^|\/)invite\/?$/.test(location.pathname);
  }

  function takeToken(): string {
    const fromLink = location.hash.slice(1).trim();
    if (fromLink) {
      sessionStorage.setItem(TOKEN, fromLink);
      // Keep the secret out of the address bar and browser history.
      history.replaceState(null, "", location.pathname);
    }
    return sessionStorage.getItem(TOKEN) ?? "";
  }

  const forget = () => sessionStorage.removeItem(TOKEN);
</script>

<script lang="ts">
  import { onMount, untrack } from "svelte";
  import { ApiError, type InvitePreview } from "@breadboard/api-client";
  import { api, errMsg, store } from "./store.svelte";

  let { onDone }: { onDone: () => void } = $props();

  let token = "";
  let loads = 0;
  let invite = $state<InvitePreview | null>(null);
  let problem = $state<string | null>(null);
  /** The link itself is no good, so trying again cannot help. */
  let dead = $state(false);
  let busy = $state(false);
  let devName = $state("sam");

  function fail(e: unknown) {
    dead = e instanceof ApiError && e.status === 410;
    problem = dead ? errMsg(e) : `Something went wrong: ${errMsg(e)}`;
    if (dead) {
      invite = null;
      forget();
    }
  }

  async function load() {
    const mine = ++loads;
    problem = null;
    dead = false;
    token = takeToken() || token;
    if (!token) {
      dead = true;
      problem = "This invite link isn't complete. Open the full link you were sent.";
      return;
    }
    try {
      const seen = await api.previewInvite(token);
      if (mine === loads) invite = seen;
    } catch (e) {
      if (mine === loads) fail(e);
    }
  }

  async function join() {
    busy = true;
    problem = null;
    try {
      const joined = await api.acceptInvite(token);
      await store.loadAll().catch(() => {});
      store.info(`You're on ${joined.project_name}`);
      leave();
    } catch (e) {
      fail(e);
    } finally {
      busy = false;
    }
  }

  function leave() {
    forget();
    history.replaceState(null, "", "/");
    store.view = "board";
    onDone();
  }

  // Look again once we know who is signed in: they may already be a member.
  $effect(() => {
    void (store.auth === "in" && store.me?.id);
    untrack(() => void load());
  });

  onMount(() => {
    // Opening another invite link in this tab only changes the fragment.
    const again = () => {
      if (location.hash.length < 2) return;
      invite = null;
      void load();
    };
    window.addEventListener("hashchange", again);
    return () => window.removeEventListener("hashchange", again);
  });
</script>

<svelte:head><title>Invite · breadboard</title></svelte:head>

<section class="invite" aria-label="Invite">
  {#if invite}
    <span class="who" aria-hidden="true">{invite.invited_by.slice(0, 1).toUpperCase()}</span>
    <h1>{invite.joined ? `You're already on ${invite.project_name}` : `${invite.invited_by} invited you to ${invite.project_name}`}</h1>
    {#if !invite.joined}
      <p>
        {invite.role === "editor"
          ? "You'll be able to edit issues and chat with everyone on the project."
          : "You'll be able to read and comment on issues, and chat with everyone on the project."}
      </p>
    {/if}
    {#if problem}<p class="bad" role="alert">{problem}</p>{/if}
    {#if store.auth === "in"}
      {#if invite.joined}
        <button class="primary go" onclick={leave}>Open {invite.project_name}</button>
      {:else}
        <button class="primary go" disabled={busy} onclick={join}>{busy ? "Joining..." : `Join as ${store.me?.login}`}</button>
      {/if}
      <button class="ghost other" onclick={() => void store.logout()}>Use a different account</button>
    {:else if store.auth === "out"}
      {#if store.githubLoginAllowed}
        <a class="btn go github" href="/auth/github/login?next=/invite">Continue with GitHub</a>
        <small>breadboard only uses GitHub to sign you in here. You don't need to install anything.</small>
      {/if}
      {#if store.forgejoLoginAllowed}
        <a class="btn go" href="/auth/login?next=/invite">Sign in with git.breadway.dev</a>
      {/if}
      {#if store.isDev || store.devLoginAllowed}
        <form class="dev" onsubmit={(e) => { e.preventDefault(); void store.devLogin(devName); }}>
          <input class="field" bind:value={devName} aria-label="Dev login name" />
          <button class="btn">Dev sign in</button>
        </form>
      {/if}
    {:else if store.auth === "error"}
      <p class="bad" role="alert">Can't reach breadboard right now. Your invite is still here.</p>
      <button class="primary go" onclick={() => store.retryNow()}>Try again</button>
    {:else}
      <p>Checking whether you're signed in...</p>
    {/if}
  {:else if problem}
    <h1>{dead ? "This link doesn't work" : "Couldn't open the invite"}</h1>
    <p role="alert">{problem}</p>
    {#if !dead}<button class="primary go" onclick={load}>Try again</button>{/if}
    <button class="btn go" onclick={leave}>Go to breadboard</button>
  {:else}
    <p>Opening your invite...</p>
  {/if}
</section>

<style>
  .invite {
    height: 100%;
    max-width: 440px;
    margin: 0 auto;
    padding: 24px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    text-align: center;
  }
  .who {
    width: 64px;
    height: 64px;
    border-radius: 50%;
    display: grid;
    place-items: center;
    background: var(--accent);
    color: var(--on-accent);
    font: 700 26px/1 var(--font-display);
  }
  h1 {
    margin: 6px 0 0;
    font: 700 28px/1.2 var(--font-display);
    letter-spacing: -0.025em;
    text-wrap: balance;
    overflow-wrap: anywhere;
  }
  p {
    margin: 0;
    color: var(--ink-dim);
    text-wrap: balance;
  }
  .bad {
    color: var(--danger);
  }
  small {
    color: var(--ink-3);
    font-size: 12.5px;
    text-wrap: balance;
  }
  .go {
    width: 100%;
    min-height: 44px;
    margin-top: 8px;
    justify-content: center;
    text-decoration: none;
  }
  .github {
    background: #f2f2f0;
    border-color: #f2f2f0;
    color: #16130f;
    font-weight: 600;
  }
  .other {
    min-height: 40px;
  }
  .dev {
    display: flex;
    gap: 6px;
    width: 100%;
    margin-top: 8px;
  }
  .dev input {
    flex: 1;
    min-width: 0;
  }
</style>
