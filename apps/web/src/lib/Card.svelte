<script lang="ts">
  import type { Issue } from "@breadboard/api-client";
  import { ago, claimStale, store } from "./store.svelte";
  import PriorityGlyph from "./ui/PriorityGlyph.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import { agentColor, labelColor, projectColor } from "./ui/colors";
  import Icon from "./ui/Icon.svelte";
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
  const blockers = $derived(
    issue.links
      .filter((l) => l.kind === "blocked-by")
      .map((l) => store.findIssue(l.target_id))
      .filter((t): t is Issue => !!t && t.status !== "done"),
  );
  const prs = $derived.by(() => {
    const c = claim;
    const extra = c ? [{ url: c.pr_url, number: c.pr_number, provider: (issue.provider ?? "forgejo"), repo: c.repo ?? issue.forgejo_ref?.repo ?? null }] : [];
    return linkedPrs(issue, extra, (id) => store.findIssue(id));
  });
</script>

<article
  bind:this={el}
  class="card"
  tabindex="0"
  role="link"
  aria-label="{issue.key}: {issue.title}"
  class:donec={issue.status === "done"}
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
  <span class="row">
    <span class="dot" style="--c:{projectColor(pkey)}"></span>
    <span class="key">{issue.key}</span>
    {#if issue.type === "pr"}<span class="tag" style="--c:var(--review)">PR</span>{/if}
    <span class="grow"></span>
    {#if issue.priority !== "none"}<PriorityGlyph priority={issue.priority} />{/if}
  </span>
  <strong class="title" title={issue.title}>{issue.title}</strong>
  {#if blockers.length}
    <span class="flag" style="--c:var(--danger)"><Icon name="block" size={13} />Blocked by {blockers.map((b) => b.key).join(", ")}</span>
  {/if}
  {#if claim}
    <span
      class="flag claim-flag"
      style="--c:{stale ? "var(--danger)" : agentColor(claim.agent_name)}"
      title={stale
        ? `Claimed by ${claim.agent_name} · last heartbeat ${claimAge} · claim may be abandoned`
        : `Claimed by ${claim.agent_name} · ${claim.state} · heartbeat ${claimAge}`}
    >
      {#if stale}<Icon name="clock" size={13} />{:else}<Avatar name={claim.agent_name} />{/if}
      <span class="clip"><b>{claim.agent_name}</b> {stale ? "stale · " : ""}{claim.state.replace("-", " ")}</span>
      <span class="grow"></span>
      <span>{claimAge.replace(" ago", "")}</span>
    </span>
  {:else if intents.length}
    <span class="quiet" title="{intents.map((i) => i.agent_name).join(", ")} queued for this"><Icon name="queue" size={13} />{intents.length} queued</span>
  {:else if issue.last_handoff}
    <span class="quiet handoff" title="Last handoff from {issue.last_handoff.agent_name}: {issue.last_handoff.note}"><Icon name="note" size={13} /><span class="clip">{issue.last_handoff.note}</span></span>
  {/if}
  <span class="row">
    {#each issue.labels.slice(0, MAX_LABELS) as label (label)}
      <span class="label"><span class="dot" style="--c:{labelColor(label)}"></span>{label}</span>
    {/each}
    {#if issue.labels.length > MAX_LABELS}
      <span class="meta" title={issue.labels.slice(MAX_LABELS).join(", ")}>+{issue.labels.length - MAX_LABELS}</span>
    {/if}
    {#each prs as p (p.url)}
      <a class="pull" href={p.url} target="_blank" rel="noopener noreferrer" draggable="false" title="Open {p.label} for {issue.key} in a new tab" onclick={(e) => e.stopPropagation()}>
        <Icon name="pr" size={13} />{p.number ? "#" + p.number : p.label}
      </a>
    {/each}
    <span class="grow"></span>
    {#if issue.estimate != null}<span class="meta" title="points">{issue.estimate}pt</span>{/if}
    {#if issue.forgejo_ref}
      <span class="meta" title="Synced with {issue.forgejo_ref.repo}#{issue.forgejo_ref.number}"><Icon name="sync" size={12} /></span>
    {/if}
    {#if issue.provider === "github" ? issue.forgejo_ref : issue.secondary_ref}
      {@const ghRef = issue.provider === "github" ? issue.forgejo_ref : issue.secondary_ref}
      <a
        class="meta sync gh"
        href="https://github.com/{ghRef!.repo}/{issue.type === "pr" ? "pull" : "issues"}/{ghRef!.number}"
        target="_blank"
        rel="noreferrer"
        title="GitHub ({issue.provider === "github" ? "primary" : "mirror"}): {ghRef!.repo}#{ghRef!.number}{issue.pr_state ? ` - ${issue.pr_state}` : ""}{issue.head_sha ? ` @ ${issue.head_sha.slice(0, 7)}` : ""}"
        onclick={(e) => e.stopPropagation()}
      >
        GH
        {#if issue.checks && issue.checks.length}
          <span
            class="dot ci-dot"
            class:fail={issue.checks.some((c) => c.conclusion === "failure")}
            class:ok={issue.checks.every((c) => c.conclusion === "success")}
            title="Checks: {issue.checks.map((c) => `${c.name}: ${c.conclusion ?? c.status}`).join(", ")}"
          ></span>
        {/if}
      </a>
    {/if}
    <Avatar userId={issue.assignee_id} />
  </span>
</article>
