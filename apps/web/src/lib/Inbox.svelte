<script lang="ts">
  import type { Notification } from "@breadboard/api-client";
  import { store } from "./store.svelte";

  const unread = $derived(store.notifications.filter((n) => !n.read));
  const read = $derived(store.notifications.filter((n) => n.read).slice(0, 50));

  const KIND: Record<string, string> = {
    assigned: "Assigned",
    mention: "Mention",
    cycle_started: "Cycle started",
    cycle_ended: "Cycle ended",
    review: "Review",
    digest: "Digest",
  };

  function ago(ts: string) {
    const s = (Date.now() - new Date(ts).getTime()) / 1000;
    if (s < 60) return "now";
    if (s < 3600) return `${Math.floor(s / 60)}m`;
    if (s < 86400) return `${Math.floor(s / 3600)}h`;
    if (s < 86400 * 7) return `${Math.floor(s / 86400)}d`;
    return new Date(ts).toLocaleDateString(undefined, { month: "short", day: "numeric" });
  }

  function open(n: Notification) {
    if (!n.read) void store.markRead(n.id);
    const issue = n.issue_id != null ? store.findIssue(n.issue_id) : undefined;
    if (issue) store.selectedKey = issue.key;
  }
</script>

{#snippet row(n: Notification)}
  <button class="item" class:unread={!n.read} onclick={() => open(n)}>
    <span class="row">
      {#if !n.read}<span class="dot" style="--c:var(--accent)"></span>{/if}
      <span class="tag">{(KIND[n.kind] ?? n.kind).toLowerCase()}</span>
      <span class="grow body">{n.body}</span>
      <time class="faint" datetime={n.created_at} title={new Date(n.created_at).toLocaleString()}>{ago(n.created_at)}</time>
    </span>
  </button>
{/snippet}

<div class="pad narrow inbox-view">
  <div class="row">
    <b>Unread <span class="ct">{unread.length}</span></b>
    <span class="grow"></span>
    {#if unread.length}<button onclick={() => store.markAllRead()}>Mark all read</button>{/if}
  </div>
  {#each unread as n (n.id)}{@render row(n)}{:else}<div class="empty">You're all caught up.</div>{/each}

  {#if read.length}
    <h4>Earlier</h4>
    {#each read as n (n.id)}{@render row(n)}{/each}
  {/if}

  <p class="faint">Choose what notifies you in <button class="tiny ghost" onclick={() => (store.view = "settings")}>Settings</button></p>
</div>

<style>
  .inbox-view { gap: 8px; }
  .body { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
