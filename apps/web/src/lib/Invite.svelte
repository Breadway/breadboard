<script lang="ts" module>
  // The secret is in the URL fragment, which is lost on the way through GitHub,
  // so it waits in this tab's session storage until the person comes back.
  const TOKEN = "breadboard.invite";
  const JOIN = "breadboard.invite.join";

  export function isInvitePath(): boolean {
    return /(^|\/)invite\/?$/.test(location.pathname);
  }

  function takeToken(): string {
    const fromLink = location.hash.slice(1).trim();
    if (fromLink) {
      sessionStorage.setItem(TOKEN, fromLink);
      sessionStorage.removeItem(JOIN);
      // Keep the secret out of the address bar and browser history.
      history.replaceState(null, "", location.pathname);
    }
    return sessionStorage.getItem(TOKEN) ?? "";
  }

  function forget() {
    sessionStorage.removeItem(TOKEN);
    sessionStorage.removeItem(JOIN);
  }
</script>

<script lang="ts">
  import { onMount } from "svelte";
  import { ApiError, type InvitePreview } from "@breadboard/api-client";
  import { api, errMsg, store } from "./store.svelte";

  let { onDone }: { onDone: () => void } = $props();

  let token = $state("");
  let invite = $state<InvitePreview | null>(null);
  let problem = $state<string | null>(null);
  /** The link itself is no good, so trying again cannot help. */
  let dead = $state(false);
  let busy = $state(false);
  let devName = $state("sam");

  function fail(e: unknown) {
    dead = e instanceof ApiError && e.status === 410;
    problem = dead ? errMsg(e) : `Something went wrong: ${errMsg(e)}`;
    sessionStorage.removeItem(JOIN);
    if (dead) forget();
  }

  async function load() {
    problem = null;
    dead = false;
    invite = null;
    token = takeToken();
    if (!token) {
      dead = true;
      problem = "This invite link isn't complete. Open the full link you were sent.";
      return;
    }
    // Coming back from signing in: they already chose to join.
    if (store.auth === "in" && sessionStorage.getItem(JOIN)) return join();
    try {
      invite = await api.previewInvite(token);
    } catch (e) {
      fail(e);
    }
  }

  async function join() {
    busy = true;
    problem = null;
    try {
      const joined = await api.acceptInvite(token);
      forget();
      await store.loadAll().catch(() => {});
      store.info(`You're on ${joined.project_name}`);
      leave();
    } catch (e) {
      fail(e);
      if (!dead && !invite) invite = await api.previewInvite(token).catch(() => null);
    } finally {
      busy = false;
    }
  }

  function leave() {
    history.replaceState(null, "", "/");
    store.view = "board";
    onDone();
  }

  /** Remember the choice, then sign in and come back to this page. */
  const remember = () => sessionStorage.setItem(JOIN, "1");

  async function devLogin() {
    remember();
    await store.devLogin(devName);
  }

  onMount(() => {
    void load();
    // Opening another invite link in this tab only changes the fragment.
    const again = () => location.hash.length > 1 && void load();
    window.addEventListener("hashchange", again);
    return () => window.removeEventListener("hashchange", again);
  });
</script>

<svelte:head><title>Invite · breadboard</title></svelte:head>

<section class="invite" aria-label="Invite">
  {#if invite}
    <span class="who" aria-hidden="true">{invite.invited_by.slice(0, 1).toUpperCase()}</span>
    <h1>{invite.invited_by} invited you to {invite.project_name}</h1>
    <p>
      {invite.role === "editor"
        ? "You'll be able to edit issues and chat with everyone on the project."
        : "You'll be able to read and comment on issues, and chat with everyone on the project."}
    </p>
    {#if problem}<p class="bad" role="alert">{problem}</p>{/if}
    {#if store.auth === "in"}
      <button class="primary go" disabled={busy} onclick={join}>{busy ? "Joining..." : `Join as ${store.me?.login}`}</button>
      <button class="ghost other" onclick={() => { remember(); void store.logout(); }}>Use a different account</button>
    {:else}
      {#if store.githubLoginAllowed}
        <a class="btn go github" href="/auth/github/login?next=/invite" onclick={remember}>Continue with GitHub</a>
        <small>breadboard only uses GitHub to sign you in here. You don't need to install anything.</small>
      {/if}
      {#if store.forgejoLoginAllowed}
        <a class="btn go" href="/auth/login?next=/invite" onclick={remember}>Sign in with git.breadway.dev</a>
      {/if}
      {#if store.isDev || store.devLoginAllowed}
        <form class="dev" onsubmit={(e) => { e.preventDefault(); void devLogin(); }}>
          <input class="field" bind:value={devName} aria-label="Dev login name" />
          <button class="btn">Dev sign in</button>
        </form>
      {/if}
    {/if}
  {:else if problem}
    <h1>{dead ? "This link doesn't work" : "Couldn't open the invite"}</h1>
    <p role="alert">{problem}</p>
    {#if !dead}<button class="primary go" onclick={load}>Try again</button>{/if}
    <button class="btn go" onclick={() => { forget(); leave(); }}>Go to breadboard</button>
  {:else}
    <p>{busy ? "Joining..." : "Opening your invite..."}</p>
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
    margin-top: 8px;
  }
</style>
