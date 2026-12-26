<script lang="ts">
  import { onMount } from "svelte";
  import type { Issue, ReviewRequest } from "@breadboard/api-client";
  import { ago, api, errMsg, store } from "./store.svelte";
  import Icon from "./ui/Icon.svelte";
  import { linkedPrs } from "./prLinks";

  let requests = $state<ReviewRequest[]>([]);
  let loading = $state(false);
  let error = $state("");

  async function load() {
    loading = true;
    try {
      requests = await api.listReviews({});
      error = "";
    } catch (e) {
      error = errMsg(e);
    } finally {
      loading = false;
    }
  }

  onMount(() => void load());
  $effect(() => {
    void store.reviewTick;
    void load();
  });

  const inReview = $derived(
    store.issues
      .filter((i: Issue) => i.status === "review" && i.type !== "pr")
      .sort((a, b) => b.updated_at.localeCompare(a.updated_at)),
  );
  const open = $derived(requests.filter((r) => r.state !== "approved"));
  const stateLabel: Record<string, string> = {
    requested: "Requested",
    accepted: "Accepted",
    changes_requested: "Changes requested",
    approved: "Approved",
  };
</script>

<div class="pad narrow reviews-wrap">
  {#if error}
    <div class="note row" role="alert"><span class="grow">{error}</span><button onclick={() => void load()}>Retry</button></div>
  {/if}

  <h4>Open review requests</h4>
  {#each open as r (r.id)}
    {@const direct = r.pr_url && /^https?:\/\//i.test(r.pr_url) ? r.pr_url : null}
    <div class="item review-item">
      <button class="review-open" onclick={() => (store.selectedKey = r.issue_key)}>
        <span class="row"><span class="mono">{r.issue_key}</span><b class="grow">{r.issue_title}</b></span>
        <span class="faint">{r.reviewer} · {(stateLabel[r.state] ?? r.state).toLowerCase()}{r.escalated_at ? " · escalated" : ""}{r.note ? ` · ${r.note}` : ""} · {ago(r.requested_at)}</span>
      </button>
      {#if direct}<a class="pull" href={direct} target="_blank" rel="noopener noreferrer"><Icon name="pr" size={13} />PR {r.pr_number ? `#${r.pr_number}` : "↗"}</a>{/if}
    </div>
  {:else}
    <div class="empty">{loading ? "Loading…" : "No open review requests."}</div>
  {/each}

  <h4>Cards in review</h4>
  {#each inReview as issue (issue.id)}
    {@const claim = store.claimForIssue(issue.id)}
    {@const prs = linkedPrs(issue, claim ? [{ url: claim.pr_url, number: claim.pr_number, provider: issue.provider, repo: claim.repo ?? issue.forgejo_ref?.repo ?? null }] : [], (id) => store.findIssue(id))}
    <div class="item review-item">
      <button class="review-open" onclick={() => (store.selectedKey = issue.key)}>
        <span class="row"><span class="mono">{issue.key}</span><b class="grow">{issue.title}</b></span>
        <span class="faint">{claim?.agent_name ?? "unclaimed"}</span>
      </button>
      {#each prs as pr (pr.url)}<a class="pull" href={pr.url} target="_blank" rel="noopener noreferrer" title="Open {pr.label} in a new tab"><Icon name="pr" size={13} />{pr.label}</a>{/each}
    </div>
  {:else}
    <div class="empty">Nothing in review.</div>
  {/each}
</div>

<style>
  .reviews-wrap { gap: 8px; }
  .review-item { display: flex; align-items: center; gap: 10px; }
  .review-open { flex: 1; width: 100%; min-width: 0; display: flex; flex-direction: column; align-items: flex-start; justify-content: flex-start; gap: 6px; padding: 0; border: 0; background: transparent; text-align: left; font-weight: 400; }
  .review-open:hover { background: transparent; }
</style>
