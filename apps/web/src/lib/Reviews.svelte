<script lang="ts">
  import { onMount } from "svelte";
  import type { Issue, ReviewRequest } from "@breadboard/api-client";
  import { ago, api, errMsg, store } from "./store.svelte";
  import StatusGlyph from "./ui/StatusGlyph.svelte";
  import PriorityGlyph from "./ui/PriorityGlyph.svelte";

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

<div class="reviews-wrap">
  {#if error}
    <div class="notice" role="alert">{error} <button class="btn sm" onclick={() => void load()}>Retry</button></div>
  {/if}

  <section aria-labelledby="review-requests-title">
    <div class="section-head">
      <h2 id="review-requests-title">Open review requests <span class="pill">{open.length}</span></h2>
      <button class="btn ghost sm" onclick={() => void load()} disabled={loading}>{loading ? "Refreshing…" : "Refresh"}</button>
    </div>
    {#if open.length}
      <div class="review-list">
        {#each open as r (r.id)}
          <button class="review-item" onclick={() => (store.selectedKey = r.issue_key)}>
            <span class="row">
              <span class="chip state-{r.state}">{stateLabel[r.state] ?? r.state.replace("_", " ")}</span>
              <b>{r.issue_key}</b>
              <span class="clip title">{r.issue_title}</span>
              <span class="grow"></span>
              <span class="muted">{r.reviewer}{r.reviewer_kind === "agent" ? " · agent" : ""}</span>
            </span>
            <span class="row sub">
              <span>{r.note || "No note attached to this request."}</span>
              <span class="grow"></span>
              {#if r.escalated_at}<span class="chip bad">Escalated</span>{/if}
              {#if r.pr_url}<span class="chip">PR #{r.pr_number ?? "link"}</span>{/if}
              <span class="muted">{ago(r.requested_at)}</span>
            </span>
          </button>
        {/each}
      </div>
    {:else}
      <div class="empty">No open review requests.</div>
    {/if}
  </section>

  <section aria-labelledby="in-review-title">
    <div class="section-head">
      <h2 id="in-review-title">Cards in review <span class="pill">{inReview.length}</span></h2>
    </div>
    {#if inReview.length}
      <div class="review-list">
        {#each inReview as issue (issue.id)}
          <button class="review-item" onclick={() => (store.selectedKey = issue.key)}>
            <span class="row">
              <StatusGlyph status={issue.status} size={14} />
              <b class="mono">{issue.key}</b>
              <span class="clip title">{issue.title}</span>
              <span class="grow"></span>
              <PriorityGlyph priority={issue.priority} />
              <span class="muted">{store.claimForIssue(issue.id)?.agent_name ?? "Unclaimed"}</span>
            </span>
            <span class="row sub">
              <span>{issue.labels.length ? issue.labels.join(" · ") : "No labels"}</span>
              <span class="grow"></span>
              <span class="muted">Updated {ago(issue.updated_at)}</span>
            </span>
          </button>
        {/each}
      </div>
    {:else}
      <div class="empty">Nothing is waiting in Review.</div>
    {/if}
  </section>
</div>

<style>
  .reviews-wrap { padding: 8px 22px 28px; max-width: 960px; display: flex; flex-direction: column; gap: 24px; }
  .section-head { display: flex; align-items: center; justify-content: space-between; margin-bottom: 10px; }
  .section-head h2 { font: 650 17px/1.3 var(--font-display); letter-spacing: -.02em; display: flex; align-items: center; gap: 8px; margin: 0; }
  .pill { font: 600 10px/16px var(--font-mono); min-width: 18px; padding: 0 5px; border-radius: 9px; text-align: center; background: color-mix(in srgb, var(--accent) 15%, transparent); color: var(--accent); }
  .review-list { display: flex; flex-direction: column; gap: 8px; }
  .review-item { display: flex; flex-direction: column; align-items: stretch; gap: 6px; width: 100%; text-align: left; background: var(--surface); border: 1px solid var(--line); border-radius: 12px; padding: 12px 15px; font-weight: 400; transition: transform .18s var(--ease), border-color .18s, background .18s; }
  .review-item:hover { background: var(--raise); border-color: var(--line-2); transform: translateY(-1px); }
  .review-item .row { display: flex; gap: 8px; align-items: center; flex-wrap: nowrap; min-width: 0; }
  .review-item .title { min-width: 0; font-weight: 550; color: var(--ink); }
  .review-item .sub { font-size: 12px; color: var(--ink-dim); }
  .review-item .sub > span:first-child { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .chip { display: inline-flex; align-items: center; padding: 3px 8px; border-radius: 20px; font-size: 11px; line-height: 1.2; white-space: nowrap; background: color-mix(in srgb, var(--ink) 7%, transparent); color: var(--ink-dim); }
  .chip.state-requested { color: var(--status-doing); background: color-mix(in srgb, var(--status-doing) 14%, transparent); }
  .chip.state-changes_requested, .chip.bad { color: var(--danger); background: color-mix(in srgb, var(--danger) 13%, transparent); }
  .chip.state-accepted { color: var(--status-review); background: color-mix(in srgb, var(--status-review) 14%, transparent); }
  .chip.state-approved { color: var(--ok); background: color-mix(in srgb, var(--ok) 14%, transparent); }
  .muted { color: var(--ink-dim); font-size: 12px; white-space: nowrap; }
  .empty { border: 1px dashed var(--line-2); border-radius: 14px; padding: 24px; color: var(--ink-dim); text-align: center; }
  .notice { color: var(--danger); }
  @media (max-width: 860px) { .reviews-wrap { padding: 8px 12px 22px; } .review-item .row { flex-wrap: wrap; } }
</style>
