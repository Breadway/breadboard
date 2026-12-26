<script lang="ts">
  import type { CommitAttribution, CommitModelSource } from "@breadboard/api-client";
  import { ago, api, errMsg, store } from "./store.svelte";
  import { agentColor } from "./ui/colors";

  let { issueKey }: { issueKey: string } = $props();

  let commits = $state<CommitAttribution[]>([]);
  let loading = $state(false);
  let error = $state("");

  async function load(key = issueKey) {
    if (!key) return;
    loading = true;
    error = "";
    try {
      const rows = await api.listIssueCommits(key);
      if (key === issueKey) commits = rows;
    } catch (e) {
      if (key === issueKey) {
        commits = [];
        error = errMsg(e);
      }
    } finally {
      if (key === issueKey) loading = false;
    }
  }

  $effect(() => {
    const key = issueKey;
    commits = [];
    error = "";
    if (key) void load(key);
  });

  // Recording a commit publishes card.updated, which bumps issueTick.
  $effect(() => {
    const t = store.issueTick;
    if (t.n && t.key === issueKey) void load(t.key);
  });

  function short(value: string, n = 10): string {
    return value.length > n ? value.slice(0, n) : value;
  }

  function modelLabel(commit: CommitAttribution): string | null {
    if (!commit.model) return null;
    if (!commit.provider) return commit.model;
    if (commit.model.startsWith(`${commit.provider}/`) || commit.model.includes("/")) {
      return commit.model;
    }
    return `${commit.provider}/${commit.model}`;
  }

  function sourceTitle(source: CommitModelSource): string {
    switch (source) {
      case "reported":
        return "Model reported explicitly by the agent when the commit was recorded";
      case "session":
        return "Resolved from usage data for this exact session, which recorded a single model";
      default:
        return "No model was reported and this exact session's usage did not resolve to one model";
    }
  }
</script>

<section class="commits" aria-label="Commit attribution">
  <h3>Commits <span class="tag">{commits.length}</span></h3>

  {#if error}
    <p class="err">{error}</p>
  {/if}

  {#if commits.length}
    <div class="list">
      {#each commits as commit (commit.id)}
        <article class="note commit">
          <div class="row">
            <code title={commit.sha}>{short(commit.sha)}</code>
            <span class="faint grow clip" title={commit.repo}>{commit.repo}</span>
            <span class="grow"></span>
            {#if commit.model}
              <span class="tag model" title={sourceTitle(commit.model_source)}>{modelLabel(commit)}</span>
            {:else}
              <span class="tag model unknown" title={sourceTitle("unknown")}>unknown</span>
            {/if}
          </div>
          <div class="row faint">
            <span class="agent" style="--agent:{agentColor(commit.agent_name)}">{commit.agent_name}</span>
            {#if commit.orchestrator}
              <span title={commit.orchestrator_session_id ?? "orchestrator"}>via {commit.orchestrator}</span>
            {:else if commit.orchestrator_session_id}
              <span class="mono" title={commit.orchestrator_session_id}>
                orchestrator {short(commit.orchestrator_session_id)}
              </span>
            {/if}
            {#if commit.session_id}
              <span class="mono" title={commit.session_id}>session {short(commit.session_id)}</span>
            {/if}
            {#if commit.issue_key}<span class="mono">{commit.issue_key}</span>{/if}
            <span class="grow"></span>
            <time datetime={commit.created_at} title={new Date(commit.created_at).toLocaleString()}>
              {ago(commit.created_at)}
            </time>
          </div>
          {#if commit.note}<p>{commit.note}</p>{/if}
          {#if commit.patch_id || commit.tree_sha}
            <p class="faint mono" title="Used to match a rebased or squashed commit back to this attribution">
              {#if commit.patch_id}<span>patch {short(commit.patch_id)}</span>{/if}
              {#if commit.tree_sha}<span>tree {short(commit.tree_sha)}</span>{/if}
            </p>
          {/if}
        </article>
      {/each}
    </div>
    <p class="faint">
      Only recorded commits appear here. A commit with no attribution is explicitly unknown, not guessed.
    </p>
  {:else if loading}
    <p class="faint">Loading commits…</p>
  {:else}
    <p class="faint">No commits recorded. Agents call <code>record_commit</code> after committing.</p>
  {/if}
</section>

<style>
  .commits { display: flex; flex-direction: column; gap: 10px; }
  .note { display: flex; flex-direction: column; gap: 6px; }
  .note p { margin: 0; }
  .err { margin: 0; color: var(--danger); }
</style>
