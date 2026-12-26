<script lang="ts">
  import type { Issue } from "@breadboard/api-client";
  import { ago, claimStale, store } from "./store.svelte";
  import PriorityGlyph from "./ui/PriorityGlyph.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import { agentColor, labelColor, projectColor } from "./ui/colors";
  import { linkedPrs } from "./prLinks";

  let { issue, keyboardSelected = false }: { issue: Issue; keyboardSelected?: boolean } = $props();

  const claim = $derived(store.claimForIssue(issue.id));
  const intents = $derived(
    store.claimsForIssue(issue.id).filter((c) => c.mode === "intent"),
  );
  const stale = $derived(claim ? claimStale(claim.last_heartbeat, store.clock) : false);
  const claimAge = $derived(claim ? ago(claim.last_heartbeat, store.clock) : "");

  const MAX_LABELS = 3;

  let el: HTMLElement | undefined = $state();
  let dragging = $state(false);
  $effect(() => {
    if (keyboardSelected) el?.scrollIntoView({ block: "nearest" });
  });

  // PRs that close this issue don't get their own card (see store.filtered):
  // their state surfaces here instead, so the board shows one thing, not two.
  const closingPrs = $derived(
    issue.links
      .filter((l) => l.kind === "closed-by")
      .map((l) => store.findIssue(l.target_id))
      .filter((t): t is Issue => !!t && t.type === "pr"),
  );
  const pkey = $derived(store.projectKey(issue.project_id));
  const prs = $derived.by(() => {
    const c = claim;
    const extra = c ? [{ url: c.pr_url, number: c.pr_number, provider: (issue.provider ?? "forgejo"), repo: c.repo ?? issue.forgejo_ref?.repo ?? null }] : [];
    return linkedPrs(issue, extra, (id) => store.findIssue(id));
  });
</script>

<article
  bind:this={el}
  tabindex="0"
  role="link"
  aria-label="{issue.key}: {issue.title}"
  class:done={issue.status === "done"}
  class:claimed={!!claim}
  class:stale={stale}
  style={claim ? `--agent:${agentColor(claim.agent_name)}` : undefined}
  class:selected={store.selectedKey === issue.key}
  class:kb={keyboardSelected}
  class:dragging
  draggable="true"
  ondragstart={(e) => {
    e.dataTransfer?.setData("text/plain", issue.key);
    dragging = true;
  }}
  ondragend={() => (dragging = false)}
  onclick={(e) => { if (!(e.target as HTMLElement).closest("a")) store.selectedKey = issue.key; }}
  onkeydown={(e) => { if ((e.key === "Enter" || e.key === " ") && !(e.target as HTMLElement).closest("a,button,input")) { e.preventDefault(); store.selectedKey = issue.key; } }}
>
  <div class="top">
    <span class="tick" style="background:{projectColor(pkey)}"></span>
    <span class="key">{issue.key}</span>
    {#if issue.type === "pr"}<span class="pr-tag">PR</span>{/if}
    {#if claim}
      <span
        class="agent"
        class:stale={stale}
        title={stale
          ? `Claimed by ${claim.agent_name} · last heartbeat ${claimAge} · claim may be abandoned`
          : `Claimed by ${claim.agent_name} · ${claim.state} · heartbeat ${claimAge} ago`}
      >
        {#if stale}
          <svg class="clock" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 4.8V8l2.2 1.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
        {:else}
          <svg viewBox="0 0 16 16" aria-hidden="true"><rect x="3.2" y="5" width="9.6" height="7.4" rx="2" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 2.2v2.6M6.1 8.2h.01M9.9 8.2h.01M6.4 10.4h3.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
        {/if}
        {claim.agent_name}
      </span>
    {:else if intents.length}
      <span class="queued" title="{intents.map((i) => i.agent_name).join(', ')} queued for this">
        <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4" stroke-dasharray="2.4 2.2" /><path d="M8 4.6V8l2.4 1.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
        {intents.length} queued
      </span>
    {/if}
    <span class="prio" title="{issue.priority} priority"><PriorityGlyph priority={issue.priority} /></span>
  </div>
  <div class="title" title={issue.title}>{issue.title}</div>
  {#if !claim && issue.last_handoff}
    <div class="handoff" title="Last handoff from {issue.last_handoff.agent_name}: {issue.last_handoff.note}">
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3.5 4.5h9M3.5 8h9M3.5 11.5h5.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
      <span>{issue.last_handoff.note}</span>
    </div>
  {/if}
  {#if issue.labels.length || closingPrs.length || issue.estimate != null || issue.assignee_id || issue.forgejo_ref}
    <div class="bot">
      {#each issue.labels.slice(0, MAX_LABELS) as label (label)}
        <span class="chip-label"><i style="background:{labelColor(label)}"></i>{label}</span>
      {/each}
      {#if issue.labels.length > MAX_LABELS}
        <span class="more" title={issue.labels.slice(MAX_LABELS).join(", ")}>+{issue.labels.length - MAX_LABELS}</span>
      {/if}
      {#each prs as p (p.url)}
        <a class="prc pull" href={p.url} target="_blank" rel="noopener noreferrer" draggable="false" title="Open {p.label} for {issue.key} in a new tab" onclick={(e) => e.stopPropagation()}>
          <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="4" cy="3.5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.5" /><circle cx="4" cy="12.5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.5" /><circle cx="12" cy="12.5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.5" /><path d="M4 5.3v5.4M12 10.7V6.5a2 2 0 0 0-2-2H7.5m1.5-2-2 2 2 2" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" /></svg>
          {p.number ? "#" + p.number : p.label}
        </a>
      {/each}
      {#if issue.estimate != null}<span class="est" title="{issue.estimate} points"><i></i>{issue.estimate}</span>{/if}
      <span class="grow"></span>
      {#if issue.forgejo_ref}
        <span class="sync" title="Synced with {issue.forgejo_ref.repo}#{issue.forgejo_ref.number}">
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 6.5A5 5 0 0 1 12.2 4.5M13 9.5A5 5 0 0 1 3.8 11.5M12.5 2v2.8H9.7M3.5 14v-2.8h2.8" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" /></svg>
        </span>
      {/if}
      {#if issue.provider === "github" ? issue.forgejo_ref : issue.secondary_ref}
        {@const ghRef = issue.provider === "github" ? issue.forgejo_ref : issue.secondary_ref}
        <a
          class="sync gh"
          href="https://github.com/{ghRef!.repo}/{issue.type === 'pr' ? 'pull' : 'issues'}/{ghRef!.number}"
          target="_blank"
          rel="noreferrer"
          title="GitHub ({issue.provider === 'github' ? 'primary' : 'mirror'}): {ghRef!.repo}#{ghRef!.number}{issue.pr_state ? ` - ${issue.pr_state}` : ''}{issue.head_sha ? ` @ ${issue.head_sha.slice(0, 7)}` : ''}"
          onclick={(e) => e.stopPropagation()}
        >
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 5.3v5.4M12 10.7V6.5a2 2 0 0 0-2-2H7.5m1.5-2-2 2 2 2" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" /></svg>
          {#if issue.checks && issue.checks.length}
            <i
              class="ci-dot"
              class:fail={issue.checks.some((c) => c.conclusion === 'failure')}
              class:ok={issue.checks.every((c) => c.conclusion === 'success')}
              title="Checks: {issue.checks.map((c) => `${c.name}: ${c.conclusion ?? c.status}`).join(', ')}"
            ></i>
          {/if}
        </a>
      {/if}
      <Avatar userId={issue.assignee_id} size={20} />
    </div>
  {/if}
</article>

<style>
  .card {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: 7px;
    width: 100%;
    padding: 11px 12px 10px;
    border-radius: 10px;
    background: var(--surface);
    border: 1px solid var(--line);
    text-align: left;
    cursor: grab;
    transition:
      transform 0.16s var(--ease),
      border-color 0.15s,
      box-shadow 0.16s,
      background-color 0.15s;
  }
  .card:hover {
    border-color: var(--line-2);
    background: var(--raise);
    transform: translateY(-1px);
    box-shadow: 0 8px 22px rgba(0, 0, 0, 0.35);
  }
  .card.selected {
    border-color: var(--accent);
    box-shadow: 0 0 0 1px var(--accent);
  }
  .card.kb {
    border-color: var(--accent);
    box-shadow: 0 0 0 2px color-mix(in srgb, var(--accent) 45%, transparent);
  }
  .card.dragging {
    opacity: 0.4;
  }
  .card.claimed {
    border-color: color-mix(in srgb, var(--agent, var(--ok)) 55%, transparent);
    box-shadow: 0 0 0 1px color-mix(in srgb, var(--agent, var(--ok)) 45%, transparent);
  }
  .card.claimed:hover {
    border-color: color-mix(in srgb, var(--agent, var(--ok)) 75%, transparent);
  }
  .card.claimed.stale {
    border-color: color-mix(in srgb, var(--danger) 50%, transparent);
    box-shadow: 0 0 0 1px color-mix(in srgb, var(--danger) 35%, transparent);
  }
  .agent {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font: 600 9px/1 var(--font-mono);
    letter-spacing: 0.04em;
    padding: 3px 6px 3px 5px;
    border-radius: 4px;
    max-width: 140px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--agent, var(--ok));
    background: color-mix(in srgb, var(--agent, var(--ok)) 13%, transparent);
  }
  .agent svg {
    width: 10px;
    height: 10px;
    flex: none;
  }
  .queued {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font: 600 9px/1 var(--font-mono);
    letter-spacing: 0.04em;
    padding: 3px 6px 3px 5px;
    border-radius: 4px;
    color: var(--ink-3);
    background: color-mix(in srgb, var(--ink) 5%, transparent);
    border: 1px dashed var(--line-2);
    white-space: nowrap;
  }
  .queued svg {
    width: 10px;
    height: 10px;
    flex: none;
  }
  .agent.stale {
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 12%, transparent);
  }
  .card:active {
    cursor: grabbing;
  }
  .card.done .title {
    color: var(--ink-dim);
  }
  .top {
    display: flex;
    align-items: center;
    gap: 7px;
  }
  .tick {
    width: 3px;
    height: 11px;
    border-radius: 2px;
    flex: none;
  }
  .key {
    font: 500 11px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .pr-tag {
    font: 600 9px/1 var(--font-mono);
    letter-spacing: 0.06em;
    padding: 2px 4px;
    border-radius: 3px;
    color: var(--status-review);
    background: color-mix(in srgb, var(--status-review) 14%, transparent);
  }
  .prio {
    margin-left: auto;
  }
  .title {
    font-size: 13.5px;
    font-weight: 500;
    line-height: 1.38;
    overflow-wrap: anywhere;
    text-wrap: pretty;
    display: -webkit-box;
    -webkit-line-clamp: 3;
    -webkit-box-orient: vertical;
    line-clamp: 3;
    overflow: hidden;
  }
  .handoff {
    display: flex;
    align-items: flex-start;
    gap: 5px;
    padding: 5px 7px;
    border-radius: 6px;
    border: 1px solid color-mix(in srgb, var(--accent) 28%, var(--line));
    background: color-mix(in srgb, var(--accent) 6%, transparent);
    color: var(--ink-2);
    font-size: 11px;
    line-height: 1.35;
  }
  .handoff svg {
    width: 11px;
    height: 11px;
    flex: none;
    margin-top: 2px;
    color: var(--accent);
  }
  .handoff span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .bot {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    min-height: 20px;
  }
  .grow {
    flex: 1;
  }
  .more {
    font: 500 10.5px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .prc {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font: 500 10.5px/1 var(--font-mono);
    padding: 3px 6px;
    border-radius: 5px;
    color: var(--status-review);
    background: color-mix(in srgb, var(--status-review) 12%, transparent);
  }
  .prc.merged {
    color: var(--status-done);
    background: color-mix(in srgb, var(--status-done) 12%, transparent);
  }
  .prc svg {
    width: 11px;
    height: 11px;
  }
  .est {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font: 500 10.5px/1 var(--font-mono);
    color: var(--ink-dim);
  }
  .est i {
    width: 4px;
    height: 4px;
    border-radius: 50%;
    background: var(--ink-3);
  }
  .sync {
    display: grid;
    place-items: center;
    color: var(--ink-3);
  }
  .sync svg {
    width: 12px;
    height: 12px;
  }
  .sync.gh {
    position: relative;
    text-decoration: none;
  }
  .ci-dot {
    position: absolute;
    top: 1px;
    right: 1px;
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--ink-3);
  }
  .ci-dot.ok { background: #3ba55d; }
  .ci-dot.fail { background: #d64545; }
</style>
