<script lang="ts">
  import {
    safeHttpUrl,
    type ReviewRequest,
    type ReviewState,
  } from "@breadboard/api-client";
  import { ago, api, errMsg, store } from "./store.svelte";
  import { prHrefForNumber } from "./prLinks";

  /**
   * Two modes, one component:
   * - `issueKey`: the requester's view on a card, including a create form.
   * - `reviewer`: that reviewer's queue, without a create form.
   * Both use the same records, so a human and an agent see identical rows.
   */
  let {
    issueKey = null,
    reviewer = null,
    compact = false,
  }: { issueKey?: string | null; reviewer?: string | null; compact?: boolean } = $props();

  let requests = $state<ReviewRequest[]>([]);
  let loading = $state(false);
  let busy = $state(0);
  let error = $state("");
  let showForm = $state(false);
  let createReviewer = $state("");
  let createKind = $state<"auto" | "human" | "agent">("auto");
  let createUrl = $state("");
  let createNumber = $state("");
  let createNote = $state("");
  let noteDrafts = $state<Record<number, string>>({});

  const STATE_LABEL: Record<ReviewState, string> = {
    requested: "Requested",
    accepted: "Accepted",
    changes_requested: "Changes requested",
    approved: "Approved",
  };

  const suggestions = $derived(
    [...new Set(store.roster.map((r) => r.agent_name).concat(store.me ? [store.me.login] : []))].sort(),
  );
  const outstanding = $derived(requests.filter((r) => r.state !== "approved"));

  // Mirror of the server's outcome rule (reviews::update_state): a human
  // reviewer is the signed-in user; an agent reviewer can only be acted on
  // from that agent's own queue, which is the only mode that passes
  // agent_name. Everyone else gets a read-only record instead of buttons that
  // always 403. BB-247.
  function sameAgent(a: string, b: string): boolean {
    return a.trim().toLowerCase().replace(/ /g, "-") === b.trim().toLowerCase().replace(/ /g, "-");
  }
  function canRecordOutcome(r: ReviewRequest): boolean {
    if (store.me && r.reviewer_id != null && r.reviewer_id === store.me.id) return true;
    return !!reviewer && r.reviewer_kind === "agent" && sameAgent(reviewer, r.reviewer);
  }

  async function load() {
    loading = true;
    try {
      requests = issueKey
        ? await api.listIssueReviews(issueKey)
        : await api.listReviews({ reviewer: reviewer ?? undefined, outstanding: true });
      error = "";
    } catch (e) {
      error = errMsg(e);
    } finally {
      loading = false;
    }
  }

  // Refetch when the target changes or a review event arrives.
  $effect(() => {
    void issueKey;
    void reviewer;
    void store.reviewTick;
    void load();
  });

  function prLabel(r: ReviewRequest) {
    if (r.pr_number != null) return r.pr_repo ? `${r.pr_repo}#${r.pr_number}` : `PR #${r.pr_number}`;
    return r.pr_url ? "PR link" : "no PR";
  }

  function prHref(r: ReviewRequest) {
    const direct = r.pr_url ? safeHttpUrl(r.pr_url) : null;
    if (direct) return direct;
    if (r.pr_number != null && issueKey) {
      const issue = store.issueByKey(issueKey);
      if (issue) return prHrefForNumber(issue, String(r.pr_number), store.project(issue.project_id));
    }
    return null;
  }

  async function act(id: number, state: ReviewState) {
    if (busy) return;
    busy = id;
    error = "";
    try {
      const note = (noteDrafts[id] ?? "").trim();
      await api.updateReview(id, {
        state,
        ...(note ? { note } : {}),
        ...(reviewer ? { agent_name: reviewer } : {}),
      });
      noteDrafts[id] = "";
      await load();
    } catch (e) {
      error = errMsg(e);
    } finally {
      busy = 0;
    }
  }

  async function withdraw(id: number) {
    if (busy) return;
    busy = id;
    error = "";
    try {
      await api.withdrawReview(id);
      await load();
    } catch (e) {
      error = errMsg(e);
    } finally {
      busy = 0;
    }
  }

  async function create() {
    if (!issueKey || busy) return;
    const reviewerName = createReviewer.trim();
    if (!reviewerName) {
      error = "Name the reviewer";
      return;
    }
    const number = createNumber.trim() ? Number(createNumber.trim()) : undefined;
    if (!createUrl.trim() && number == null) {
      error = "Give the request a PR URL or number";
      return;
    }
    if (number != null && !Number.isInteger(number)) {
      error = "PR number must be a whole number";
      return;
    }
    busy = -1;
    error = "";
    try {
      await api.requestReview(issueKey, {
        reviewer: reviewerName,
        ...(createKind !== "auto" ? { reviewer_kind: createKind } : {}),
        ...(createUrl.trim() ? { pr_url: createUrl.trim() } : {}),
        ...(number != null ? { pr_number: number } : {}),
        ...(createNote.trim() ? { note: createNote.trim() } : {}),
      });
      showForm = false;
      createReviewer = "";
      createKind = "auto";
      createUrl = "";
      createNumber = "";
      createNote = "";
      await load();
    } catch (e) {
      error = errMsg(e);
    } finally {
      busy = 0;
    }
  }
</script>

<section class="sec reviews" class:compact>
  <h3>
    Reviews
    {#if outstanding.length}<span class="tag" style="--c:var(--warn)" title="Outstanding requests block done">{outstanding.length} open</span>{/if}
    <span class="grow"></span>
    {#if issueKey}
      <button class="tiny" onclick={() => (showForm = !showForm)}>{showForm ? "Cancel" : "+ Request"}</button>
    {/if}
  </h3>

  {#if error}<p class="err">{error}</p>{/if}

  {#if showForm && issueKey}
    <div class="col">
      <div class="row">
        <input
          class="field"
          list="reviewer-names"
          placeholder="Reviewer (human login or agent name)"
          bind:value={createReviewer}
          aria-label="Reviewer"
        />
        <select class="field kind-sel" bind:value={createKind} aria-label="Reviewer kind">
          <option value="auto">Auto</option>
          <option value="human">Human</option>
          <option value="agent">Agent</option>
        </select>
      </div>
      <datalist id="reviewer-names">
        {#each suggestions as name (name)}<option value={name}></option>{/each}
      </datalist>
      <div class="row">
        <input class="field" placeholder="PR URL" bind:value={createUrl} aria-label="PR URL" />
        <input class="field num" placeholder="PR #" bind:value={createNumber} aria-label="PR number" />
      </div>
      <input class="field" placeholder="What should they look at? (optional)" bind:value={createNote} aria-label="Review note" />
      <div class="row">
        <button class="primary" disabled={busy !== 0} onclick={create}>
          {busy === -1 ? "Requesting…" : "Request review"}
        </button>
      </div>
    </div>
  {/if}

  {#each requests as r (r.id)}
    <div class="note col req" class:done={r.state === "approved"} class:esc={!!r.escalated_at}>
      <div class="row">
        <span class="tag chip state-{r.state}" style="--c:{r.state === "approved" ? "var(--ok)" : r.state === "changes_requested" ? "var(--danger)" : "var(--warn)"}">{STATE_LABEL[r.state]}</span>
        <b class="who">{r.reviewer}</b>
        <span class="faint">{r.reviewer_kind}</span>
        {#if r.escalated_at}<span class="tag" style="--c:var(--danger)" title="Untouched past the escalation threshold">escalated</span>{/if}
        <span class="grow"></span>
        {#if prHref(r)}
          <a class="pr" href={prHref(r)} target="_blank" rel="noreferrer">{prLabel(r)}</a>
        {:else}
          <span class="pr dim">{prLabel(r)}</span>
        {/if}
        <time title={new Date(r.requested_at).toLocaleString()}>{ago(r.requested_at)}</time>
      </div>
      {#if !compact}
        <div class="row faint">
          <button class="tiny ghost key" onclick={() => (store.selectedKey = r.issue_key)}>{r.issue_key}</button>
          <span class="tx">{r.issue_title}</span>
          {#if r.requested_by_login}<span class="dim">asked by {r.requested_by_login}</span>{/if}
        </div>
      {/if}
      {#if r.note}<p>{r.note}</p>{/if}
      {#if r.state === "approved"}
        {#if r.responded_at}
          <div class="row faint"><span class="dim">resolved {ago(r.responded_at)}</span></div>
        {/if}
      {:else if r.requested_by === store.me?.id}
        <div class="row">
          <span class="faint">Waiting on {r.reviewer}. Only the reviewer records the outcome.</span>
          <span class="grow"></span>
          <button class="tiny" disabled={busy === r.id} onclick={() => withdraw(r.id)}>
            {busy === r.id ? "Withdrawing…" : "Withdraw"}
          </button>
        </div>
      {:else}
        <div class="row">
          {#if canRecordOutcome(r)}
            <input
              class="field note-in"
              placeholder="Outcome note (optional)"
              bind:value={noteDrafts[r.id]}
              aria-label="Review outcome note"
            />
            <button class="tiny" disabled={busy === r.id} onclick={() => act(r.id, "accepted")}>Accept</button>
            <button class="tiny" disabled={busy === r.id} onclick={() => act(r.id, "changes_requested")}>Changes</button>
            <button class="tiny" disabled={busy === r.id} onclick={() => act(r.id, "approved")}>Approve</button>
          {:else}
            <span class="faint">Read-only: only {r.reviewer} can record the outcome.</span>
          {/if}
        </div>
      {/if}
    </div>
  {:else}
    <p class="faint">{loading ? "Loading…" : issueKey ? "No review requests on this issue." : "No open review requests."}</p>
  {/each}
</section>

<style>
  .err { margin: 0; color: var(--danger); font-size: 12px; }
  .row { flex-wrap: wrap; }
  .field { flex: 1; min-width: 0; }
  .num { flex: 0 0 80px; }
  .note { display: flex; flex-direction: column; gap: 8px; }
  .note p { margin: 0; white-space: pre-wrap; }
</style>
