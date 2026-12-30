<script lang="ts">
  import { onMount } from "svelte";
  import { fly } from "svelte/transition";
  import {
    PRIORITIES,
    safeHttpUrl,
    STATUSES,
    type ActivityEntry,
    type Comment,
    type Issue,
    type IssueDetail,
    type IssueLink,
    type IssuePatch,
    type LinkKind,
    type IssueDispatchRecord,
    type ReviewRequest,
  } from "@breadboard/api-client";
  import { ago, api, claimStale, errMsg, store, statusName } from "./store.svelte";
  import { renderMarkdown } from "./markdown";
  import Menu, { type MenuItem } from "./ui/Menu.svelte";
  import StatusGlyph from "./ui/StatusGlyph.svelte";
  import PriorityGlyph from "./ui/PriorityGlyph.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import Ring from "./ui/Ring.svelte";
  import Icon from "./ui/Icon.svelte";
  import UsageStats from "./UsageStats.svelte";
  import Artifacts from "./Artifacts.svelte";
  import Commits from "./Commits.svelte";
  import IssueSessions from "./IssueSessions.svelte";
  import { agentColor, labelColor, projectColor } from "./ui/colors";
  import ReviewPanel from "./ReviewPanel.svelte";
  import { linkedPrs, prHrefForNumber } from "./prLinks";

  // The issue's fields come straight from the store, so a drag on the board,
  // a live event from someone else, or a refused save (which leaves the store
  // untouched) all show here immediately. Only comments and activity, which
  // the store doesn't hold, are fetched per issue.
  let fetched = $state<IssueDetail | null>(null);
  const issue = $derived(store.issueByKey(store.selectedKey) ?? (fetched?.key === store.selectedKey ? fetched : null));

  let comments = $state<Comment[]>([]);
  let activity = $state<ActivityEntry[]>([]);
  let privateNote = $state<string | null>(null);
  let loadedKey = $state<string | null>(null);
  let loading = $state(false);

  let titleDraft = $state("");
  let titleFocused = $state(false);
  let titleEl: HTMLTextAreaElement | undefined = $state();
  type Edit = { text: string; saving: boolean; failed: boolean };
  const edits = $state<Record<string, Edit>>({});
  const edit = $derived(issue && edits[issue.key]);
  let labelDraft = $state("");
  const drafts = $state<Record<string, string>>({});
  const pending = $state<Record<string, boolean>>({});
  const commentDraft = $derived(issue ? drafts[issue.key] ?? "" : "");
  const posting = $derived(issue && pending[issue.key]);
  let confirmingDelete = $state(false);
  let addingLink = $state(false);
  let claiming = $state(false);
  // BB-155 dispatch state, loaded with the issue thread.
  let dispatchRecord = $state<IssueDispatchRecord | null>(null);
  let dispatching = $state(false);
  let dispatchAgent = $state("");
  let dispatchNote = $state("");
  let dispatchBusy = $state(false);
  let dispatchError = $state<string | null>(null);
  let claimAgent = $state("");
  let claimNote = $state("");
  let claimMode = $state<"exclusive" | "intent">("exclusive");
  let claimBusy = $state(false);
  let linkKind = $state<LinkKind>("blocks");
  let linkTarget = $state("");
  let linkBusy = $state(false);
  let showHistory = $state(false);
  let reviewRequests = $state<ReviewRequest[]>([]);
  let tabs = $state<Record<string, string>>({});
  const activeTab = $derived(tabs[store.selectedKey ?? ""] ?? "overview");
  function setTab(t: string) { if (store.selectedKey) tabs[store.selectedKey] = t; }
  const prLinks = $derived.by(() => {
    if (!issue) return [];
    const extra = [
      ...(claim ? [{ url: claim.pr_url, number: claim.pr_number, provider: issue.provider, repo: claim.repo ?? issue.forgejo_ref?.repo ?? null }] : []),
      ...reviewRequests.map((r) => ({ url: r.pr_url, number: r.pr_number, provider: issue.provider, repo: r.pr_repo ?? issue.forgejo_ref?.repo ?? null })),
    ];
    return linkedPrs(issue, extra, (id) => store.findIssue(id));
  });

  const POINTS = [1, 2, 3, 5, 8, 13];
  const manualLinkKinds: LinkKind[] = ["blocks", "blocked-by", "relates-to"];
  const linkLabels: Record<string, string> = {
    closes: "Closes",
    "closed-by": "Closed by",
    blocks: "Blocks",
    "blocked-by": "Blocked by",
    "relates-to": "Relates to",
  };

  async function load(key: string) {
    loading = true;
    try {
      const [d, a, disp, rv, note] = await Promise.all([
        api.getIssue(key),
        api.getActivity(key).catch(() => [] as ActivityEntry[]),
        api.getIssueDispatch(key).catch(() => ({ dispatch: null })),
        api.listIssueReviews(key).catch(() => [] as ReviewRequest[]),
        api.getPrivateNote(key).catch(() => null),
      ]);
      // A slower response for an issue you've already left must not land
      // in this panel.
      if (store.selectedKey !== key) return;
      fetched = d;
      comments = d.comments;
      activity = a;
      dispatchRecord = disp.dispatch;
      reviewRequests = rv;
      privateNote = note?.body ?? null;
      loadedKey = key;
    } catch {
      if (store.selectedKey === key) store.flash(`Couldn't load ${key}`);
    } finally {
      if (store.selectedKey === key) loading = false;
    }
  }

  // New issue selected: reset local UI state and fetch its thread.
  $effect(() => {
    const key = store.selectedKey;
    confirmingDelete = false;
    addingLink = false;
    dispatching = false;
    dispatchError = null;
    labelDraft = "";
    if (loadedKey !== key) privateNote = null;
    if (!key) {
      comments = [];
      activity = [];
      loadedKey = null;
      return;
    }
    if (loadedKey !== key) {
      comments = [];
      activity = [];
    }
    void load(key);
  });

  // A live event touched the open issue: refresh comments and activity.
  $effect(() => {
    const t = store.issueTick;
    if (t.n && t.key === store.selectedKey && t.key === loadedKey) void load(t.key);
  });
  $effect(() => {
    void store.reviewTick;
    if (store.selectedKey && store.selectedKey === loadedKey) void load(store.selectedKey);
  });

  // Keep the title draft in step with the store unless you're typing in it.
  $effect(() => {
    const t = issue?.title ?? "";
    if (!titleFocused) titleDraft = t;
  });

  // Grow the title to fit. Measured a frame later: while the panel is still
  // sliding in, scrollHeight can read 0 and would collapse it.
  function fitTitle() {
    if (!titleEl) return;
    titleEl.style.height = "auto";
    const scroll = titleEl.scrollHeight;
    if (!scroll) return;
    // The field is border-box, so the border has to be added back: setting
    // height to scrollHeight alone left the last line clipped by 2px.
    const border = titleEl.offsetHeight - titleEl.clientHeight;
    titleEl.style.height = scroll + border + "px";
  }
  $effect(() => {
    void titleDraft;
    void titleEl;
    const id = requestAnimationFrame(fitTitle);
    return () => cancelAnimationFrame(id);
  });

  // A width change re-wraps the title, so the fitted height changes too.
  onMount(() => {
    const onResize = () => fitTitle();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  });

  async function save(patch: IssuePatch) {
    if (!issue) return;
    await store.patch(issue.key, patch);
  }

  function saveTitle() {
    titleFocused = false;
    const t = titleDraft.trim();
    if (issue && t && t !== issue.title) void save({ title: t });
    else titleDraft = issue?.title ?? "";
  }

  function startBody() {
    if (issue) edits[issue.key] = { text: issue.body, saving: false, failed: false };
  }
  function discardBody() {
    if (issue && !edit?.saving) delete edits[issue.key];
  }
  async function saveBody() {
    if (!issue || !edit || edit.saving) return;
    const { key, body } = issue;
    const draft = edit;
    const submitted = draft.text;
    draft.saving = true;
    draft.failed = submitted !== body && !(await store.patch(key, { body: submitted }));
    draft.saving = false;
    if (!draft.failed && submitted === draft.text) delete edits[key];
  }

  function addLabel() {
    if (!issue) return;
    const add = labelDraft.split(",").map((s) => s.trim()).filter(Boolean);
    labelDraft = "";
    const next = [...new Set([...issue.labels, ...add])];
    if (next.length !== issue.labels.length) void save({ labels: next });
  }
  function removeLabel(l: string) {
    if (issue) void save({ labels: issue.labels.filter((x) => x !== l) });
  }

  const claim = $derived(issue ? store.claimForIssue(issue.id) : undefined);
  const safePrUrl = $derived(claim ? (safeHttpUrl(claim.pr_url) ?? (claim.pr_number && issue ? prHrefForNumber(issue, String(claim.pr_number), store.project(issue.project_id)) : null)) : null);
  const intents = $derived(
    issue ? store.claimsForIssue(issue.id).filter((c) => c.mode === "intent") : [],
  );
  const claimStaleFlag = $derived(claim ? claimStale(claim.last_heartbeat, store.clock) : false);
  const claimAge = $derived(claim ? ago(claim.last_heartbeat, store.clock) : "");

  let evidenceCount = $state(0);
  let commitCount = $state(0);
  $effect(() => {
    const key = store.selectedKey;
    void activeTab;
    void store.issueTick;
    if (!key) return;
    void api.listIssueArtifacts(key).then((r) => { if (store.selectedKey === key) evidenceCount = r.length; }).catch(() => {});
    void api.listIssueCommits(key).then((r) => { if (store.selectedKey === key) commitCount = r.length; }).catch(() => {});
  });
  const openReviews = $derived(reviewRequests.filter((r) => r.state !== "approved").length);
  const tabList = $derived([
    { id: "overview", label: "Overview", n: 0 },
    { id: "agent", label: "Agent", n: claim ? "•" : intents.length },
    { id: "review", label: "Review", n: openReviews },
    { id: "evidence", label: "Evidence", n: evidenceCount },
    { id: "code", label: "Code", n: commitCount },
  ]);
  let tabsEl: HTMLElement | undefined = $state();
  let ink = $state({ left: 0, width: 0 });
  $effect(() => {
    void activeTab;
    void tabList;
    const nav = tabsEl;
    if (!nav) return;
    const id = requestAnimationFrame(() => {
      const b = nav.querySelector<HTMLElement>("button.sel");
      if (b) ink = { left: b.offsetLeft, width: b.offsetWidth };
    });
    return () => cancelAnimationFrame(id);
  });
  const blockers = $derived(
    (issue?.links ?? [])
      .filter((l) => l.kind === "blocked-by")
      .map((l) => store.findIssue(l.target_id))
      .filter((t): t is Issue => !!t && t.status !== "done"),
  );
  /** Roster rows as dispatch targets: paused or budget-full names stay
   *  selectable here only as disabled options so the refusal reason is
   *  visible where the choice is made (the server still enforces). */
  const dispatchTargets = $derived(
    store.roster
      .map((r) => ({
        name: r.agent_name,
        disabled: r.paused || (r.exclusive_limit > 0 && r.exclusive_count >= r.exclusive_limit),
        why: r.paused ? "paused" : "at claim budget",
      }))
      .sort((x, y) => x.name.localeCompare(y.name)),
  );

  async function doDispatch() {
    if (!issue || !dispatchAgent) return;
    dispatchBusy = true;
    dispatchError = null;
    try {
      dispatchRecord = await api.dispatchIssue(issue.key, {
        agent_name: dispatchAgent,
        note: dispatchNote.trim() || undefined,
      });
      dispatching = false;
      dispatchNote = "";
      void store.loadAgents();
    } catch (e) {
      dispatchError = errMsg(e);
    } finally {
      dispatchBusy = false;
    }
  }

  async function doClearDispatch() {
    if (!issue) return;
    dispatchBusy = true;
    dispatchError = null;
    try {
      dispatchRecord = await api.clearIssueDispatch(issue.key);
      void store.loadAgents();
    } catch (e) {
      dispatchError = errMsg(e);
    } finally {
      dispatchBusy = false;
    }
  }

  async function doClaim() {
    if (!issue) return;
    const agent_name = claimAgent.trim() || store.me?.login || "agent";
    claimBusy = true;
    const ok = await store.claim(issue.key, {
      agent_name,
      mode: claimMode,
      note: claimNote.trim() || undefined,
    });
    claimBusy = false;
    if (ok) {
      claiming = false;
      claimAgent = "";
      claimNote = "";
    }
  }

  const statusItems = $derived<MenuItem[]>(
    STATUSES.map((s, i) => ({
      label: statusName(s),
      glyph: { status: s },
      hint: String(i + 1),
      current: issue?.status === s,
      run: () => issue && void store.move(issue.key, s),
    })),
  );
  const priorityItems = $derived<MenuItem[]>(
    [...PRIORITIES].reverse().map((p) => ({
      label: p === "none" ? "No priority" : statusName(p),
      glyph: { priority: p },
      current: issue?.priority === p,
      run: () => void save({ priority: p }),
    })),
  );
  const assigneeItems = $derived<MenuItem[]>([
    { label: store.me ? `${store.me.login} (you)` : "Me", glyph: { dot: "#d98a3d" }, current: issue?.assignee_id === store.me?.id, run: () => void save({ assignee_id: store.me?.id ?? null }) },
    { label: "Unassigned", current: issue?.assignee_id == null, run: () => void save({ assignee_id: null }) },
  ]);
  const pointItems = $derived<MenuItem[]>([
    { label: "No estimate", current: issue?.estimate == null, run: () => void save({ estimate: null }) },
    ...[...new Set([...POINTS, ...(issue?.estimate != null ? [issue.estimate] : [])])]
      .sort((a, b) => a - b)
      .map((n) => ({ label: `${n} ${n === 1 ? "point" : "points"}`, current: issue?.estimate === n, run: () => void save({ estimate: n }) })),
  ]);
  const projectItems = $derived<MenuItem[]>(
    store.projects
      .filter((p) => !p.archived || p.id === issue?.project_id)
      .map((p) => ({
        label: `${p.key} · ${p.name}`,
        glyph: { dot: projectColor(p.key) },
        current: p.id === issue?.project_id,
        run: () => issue && p.id !== issue.project_id && void store.moveProject(issue.key, p.key),
      })),
  );
  const cycleItems = $derived<MenuItem[]>([
    { label: "No cycle", current: issue?.cycle_id == null, run: () => void save({ cycle_id: null }) },
    ...store.cycles.map((c) => ({
      label: `${c.name}${c.closed ? " (closed)" : ""}`,
      current: issue?.cycle_id === c.id,
      run: () => void save({ cycle_id: c.id }),
    })),
  ]);
  const epicItems = $derived<MenuItem[]>([
    { label: "No epic", current: issue?.epic_id == null, run: () => void save({ epic_id: null }) },
    ...store.epics
      .filter((e) => !e.archived || e.id === issue?.epic_id)
      .map((e) => ({ label: `${e.key} · ${e.title}`, glyph: { text: "◆" }, current: issue?.epic_id === e.id, run: () => void save({ epic_id: e.id }) })),
  ]);

  async function copy(text: string, what: string) {
    try {
      await navigator.clipboard.writeText(text);
      store.info(`Copied ${what}`);
    } catch {
      store.flash(`Couldn't copy ${what}`);
    }
  }
  const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 40);
  const moreItems = $derived<MenuItem[]>(
    issue
      ? [
          { label: "Copy key", run: () => void copy(issue.key, issue.key) },
          { label: "Copy link", run: () => void copy(`${store.serverBase}/#${issue.key}`, "link") },
          { label: "Copy branch name", run: () => void copy(`fix/${issue.key.toLowerCase()}-${slug(issue.title)}`, "branch name") },
          { label: "Delete issue…", danger: true, run: () => (confirmingDelete = true) },
        ]
      : [],
  );

  const selectedCycle = $derived(store.cycles.find((c) => c.id === issue?.cycle_id));
  const cycleDone = $derived(selectedCycle ? store.issues.filter((i) => i.cycle_id === selectedCycle.id && i.status === "done").length : 0);
  const cycleTotal = $derived(selectedCycle ? store.issues.filter((i) => i.cycle_id === selectedCycle.id).length : 0);
  const selectedEpic = $derived(store.epics.find((e) => e.id === issue?.epic_id));
  const project = $derived(issue ? store.project(issue.project_id) : undefined);

  async function resolveTargetId(keyOrId: string): Promise<number | null> {
    const t = keyOrId.trim();
    if (!t) return null;
    const known = store.issues.find((i) => i.key.toLowerCase() === t.toLowerCase());
    if (known) return known.id;
    if (/^\d+$/.test(t)) return Number(t);
    try {
      return (await api.getIssue(t.toUpperCase())).id;
    } catch {
      return null;
    }
  }

  async function addLink() {
    if (!issue || !linkTarget.trim()) return;
    linkBusy = true;
    try {
      const targetId = await resolveTargetId(linkTarget);
      if (targetId === null) return store.flash(`No issue called "${linkTarget.trim()}"`);
      if (targetId === issue.id) return store.flash("An issue can't link to itself");
      if (!issue.links.some((l) => l.kind === linkKind && l.target_id === targetId)) {
        await save({ links: [...issue.links, { kind: linkKind, target_id: targetId }] });
      }
      linkTarget = "";
      addingLink = false;
    } finally {
      linkBusy = false;
    }
  }

  function removeLink(link: IssueLink) {
    if (issue) void save({ links: issue.links.filter((l) => !(l.kind === link.kind && l.target_id === link.target_id)) });
  }

  async function postComment() {
    if (!issue || !commentDraft.trim() || posting) return;
    const key = issue.key;
    const submitted = commentDraft;
    pending[key] = true;
    try {
      const c = await api.addComment(key, submitted.trim());
      if (store.selectedKey === key && !comments.some((item) => item.id === c.id)) comments = [...comments, c];
      if (drafts[key] === submitted) delete drafts[key];
    } catch (e) {
      store.flash(`Couldn't post the comment: ${errMsg(e)}`);
    } finally {
      delete pending[key];
    }
  }

  type Entry = { at: string; c?: Comment; a?: ActivityEntry };
  const timeline = $derived<Entry[]>(
    [...activity.map((a) => ({ at: a.at, a })), ...comments.map((c) => ({ at: c.created_at, c }))].sort((x, y) =>
      x.at.localeCompare(y.at),
    ),
  );

  const FIELD: Record<string, string> = {
    assignee_id: "assignee",
    epic_id: "epic",
    cycle_id: "cycle",
    estimate: "points",
    agent_claim: "agent claim",
    agent_state: "agent state",
    agent_release: "agent release",
    agent_pr: "agent PR",
    commit: "commit attribution",
  };
  // Activity stores raw column values; turn ids back into names.
  function val(field: string, v: string | null): string {
    if (v == null || v === "") return "none";
    const n = Number(v);
    if (field === "assignee_id") return n === store.me?.id ? store.me.login : `user #${v}`;
    if (field === "cycle_id") return store.cycles.find((c) => c.id === n)?.name ?? `cycle #${v}`;
    if (field === "epic_id") return store.epics.find((e) => e.id === n)?.key ?? `epic #${v}`;
    return v;
  }
  function providerName(provider?: string) {
    return provider === "github" ? "GitHub" : "Forgejo";
  }
  function who(a: ActivityEntry) {
    if (a.actor) return a.actor;
    if (a.field === "created" && issue?.reporter_id === store.me?.id) return store.me?.login ?? "Unknown user";
    if (a.source === "breadboard") return "Unknown user";
    return `${providerName(issue?.provider)} sync`;
  }
  // BB-248: the timeline is a summary, not a dump. Long field values keep the
  // full text in a tooltip and show a bounded prefix inline.
  const VALUE_LIMIT = 140;
  function shortVal(field: string, v: string | null): string {
    const full = val(field, v);
    if (full.length <= VALUE_LIMIT) return full;
    return full.slice(0, VALUE_LIMIT).trimEnd() + "…";
  }
  function author(c: Comment) {
    if (c.author_display_name?.trim()) return c.author_display_name;
    if (c.author_login) return c.author_login;
    if (c.author_id != null && c.author_id === store.me?.id) return store.me.login;
    return c.external_id ? "Unknown user" : "Someone";
  }
  function when(ts: string) {
    const d = new Date(ts);
    const today = new Date().toDateString() === d.toDateString();
    return today
      ? d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })
      : d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
  }
</script>

{#if store.selectedKey}
  <aside class="drawer" aria-label="Issue {store.selectedKey}" transition:fly={{ x: 60, duration: 220, opacity: 0.4 }}>
    <header>
      {#if issue}<StatusGlyph status={issue.status} />{/if}
      <span class="mono key">{store.selectedKey}</span>
      {#each prLinks as pr (pr.url)}
        <a class="pull" href={pr.url} target="_blank" rel="noopener noreferrer" title="Open {pr.label} in a new tab"><Icon name="pr" size={13} />{pr.label}</a>
      {/each}
      {#if issue?.forgejo_ref}
        <span class="faint clip" title={`Synced with ${providerName(issue?.provider)}`}>
          {issue.forgejo_ref.repo}#{issue.forgejo_ref.number}
        </span>
      {/if}
      {#if issue?.milestone}<span class="faint clip" title={`${providerName(issue?.provider)} milestone`}>◆ {issue.milestone}</span>{/if}
      {#if issue?.secondary_ref}
        <span class="faint clip" title={`Mirror ref on ${providerName(issue.secondary_ref.provider)}`}>
          {issue.secondary_ref.repo}#{issue.secondary_ref.number}
        </span>
      {/if}
      {#if issue?.provider === "github" && issue?.forgejo_ref}
        <a
          class="faint"
          href="https://github.com/{issue.forgejo_ref.repo}/{issue.type === 'pr' ? 'pull' : 'issues'}/{issue.forgejo_ref.number}"
          target="_blank"
          rel="noreferrer"
          title="GitHub (primary)"
        >
          GitHub
        </a>
      {/if}
      <span class="grow"></span>
      {#if issue}
        <Menu items={moreItems} title="More actions" align="right">
          {#snippet trigger()}<Icon name="more" size={16} />{/snippet}
        </Menu>
      {/if}
      <button class="ghost" title="Close (Esc)" aria-label="Close" onclick={() => (store.selectedKey = null)}><Icon name="x" size={16} /></button>
    </header>

    {#if !issue}
      <p class="faint pad">{loading ? "Loading…" : "This issue isn't available."}</p>
    {:else}
      <div class="dhead">
        <textarea
          class="title title-in"
          rows="1"
          bind:this={titleEl}
          bind:value={titleDraft}
          aria-label="Title"
          onfocus={() => (titleFocused = true)}
          onblur={saveTitle}
          onkeydown={(e) => { if (e.key === "Enter") { e.preventDefault(); e.currentTarget.blur(); } }}
        ></textarea>

        <div class="chips">
          <Menu items={statusItems} triggerClass="prop-chip">
            {#snippet trigger()}<StatusGlyph status={issue.status} size={13} />{statusName(issue.status)}{/snippet}
          </Menu>
          <Menu items={priorityItems} triggerClass="prop-chip">
            {#snippet trigger()}<PriorityGlyph priority={issue.priority} size={13} />{#if issue.priority === "none"}<Icon name="plus" size={11} />Priority{:else}{statusName(issue.priority)}{/if}{/snippet}
          </Menu>
          <Menu items={assigneeItems} triggerClass="prop-chip">
            {#snippet trigger()}
              {#if issue.assignee_id == null}<Icon name="plus" size={11} />Assignee{:else}<Avatar userId={issue.assignee_id} size={17} />{issue.assignee_id === store.me?.id ? store.me?.login : `User #${issue.assignee_id}`}{/if}
            {/snippet}
          </Menu>
          <Menu items={projectItems} triggerClass="prop-chip" filter>
            {#snippet trigger()}<span class="dot" style="--c:{projectColor(project?.key ?? '?')}"></span><span>{project?.key ?? "?"} {project?.name ?? ""}</span>{/snippet}
          </Menu>
          <Menu items={cycleItems} triggerClass="prop-chip">
            {#snippet trigger()}{#if selectedCycle}<Ring done={cycleDone} total={cycleTotal} size={14} /><span>{selectedCycle.name}</span>{:else}<Icon name="plus" size={11} />Cycle{/if}{/snippet}
          </Menu>
          <Menu items={epicItems} triggerClass="prop-chip" filter>
            {#snippet trigger()}{#if selectedEpic}<span>{selectedEpic.key} {selectedEpic.title}</span>{:else}<Icon name="plus" size={11} />Epic{/if}{/snippet}
          </Menu>
          <Menu items={pointItems} triggerClass="prop-chip">
            {#snippet trigger()}{#if issue.estimate == null}<Icon name="plus" size={11} />Points{:else}{issue.estimate} pt{/if}{/snippet}
          </Menu>
          {#each issue.labels as l (l)}
            <span class="label">{l}<button class="rm" aria-label="Remove label {l}" onclick={() => removeLabel(l)}><Icon name="x" size={10} /></button></span>
          {/each}
          <input
            class="addlabel"
            placeholder="+ label"
            aria-label="Add labels"
            bind:value={labelDraft}
            onkeydown={(e) => { if (e.key === "Enter" || e.key === ",") { e.preventDefault(); addLabel(); } }}
            onblur={addLabel}
          />
        </div>
      </div>

      <div class="dtabs" role="tablist" aria-label="Issue sections" bind:this={tabsEl}>
        {#each tabList as t (t.id)}
          <button role="tab" class:sel={activeTab === t.id} aria-selected={activeTab === t.id} onclick={() => setTab(t.id)}>{t.label}{#if t.n}<span class="ct">{t.n}</span>{/if}</button>
        {/each}
        <i class="ink" style="left:{ink.left}px;width:{ink.width}px"></i>
      </div>

      <div class="dbody body">
        {#if activeTab === "overview"}
        <div class="nowbar">
          {#each blockers as b (b.id)}
            <button class="pill bad" onclick={() => (store.selectedKey = b.key)}><Icon name="block" size={13} />Blocked by {b.key}</button>
          {/each}
          {#if claim}
            <button class="pill" style="--c:{claimStaleFlag ? "var(--danger)" : agentColor(claim.agent_name)}" onclick={() => setTab("agent")}>
              <Avatar name={claim.agent_name} /><b>{claim.agent_name}</b> {claimStaleFlag ? "stale" : claim.state.replace("-", " ")}
            </button>
          {:else}
            <button class="pill idle" onclick={() => setTab("agent")}>
              {#if dispatchRecord?.status === "active"}<Icon name="queue" size={13} />Dispatched to {dispatchRecord.agent_name}{:else}<Icon name="plus" size={13} />Claim or dispatch{/if}
            </button>
          {/if}
          {#if openReviews}
            <button class="pill warn" onclick={() => setTab("review")}><Icon name="clock" size={13} />{openReviews} review waiting</button>
          {/if}
        </div>

        <section class="sec">
          <h3>Description<span class="grow"></span>{#if !edit}<button class="tiny ghost" onclick={startBody}>Edit</button>{/if}</h3>
          {#if edit}
            <!-- svelte-ignore a11y_autofocus -->
            <textarea
              class="field desc"
              rows="8"
              autofocus
              bind:value={edit.text}
              placeholder="Markdown works here."
              onkeydown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === "Enter") void saveBody();
                if (e.key === "Escape") {
                  e.stopPropagation();
                  discardBody();
                }
              }}
            ></textarea>
            <div class="row">
              <span class="faint grow">Ctrl ↵ to save · Esc to cancel</span>
              <button class="ghost" disabled={edit.saving} onclick={discardBody}>Cancel</button>
              <button class="primary" disabled={edit.saving} onclick={saveBody}>{edit.saving ? "Saving…" : edit.failed ? "Retry" : "Save"}</button>
            </div>
          {:else if issue.body.trim()}
            <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_static_element_interactions -->
            <div class="md prose" role="presentation" ondblclick={startBody}>{@html renderMarkdown(issue.body)}</div>
          {:else}
            <button class="empty-desc ghost" onclick={startBody}>Add a description…</button>
          {/if}
          {#if selectedEpic?.description?.trim()}
            <p class="faint epic-desc"><span class="tag">{selectedEpic.key}</span> {selectedEpic.description}</p>
          {/if}
        </section>

        {#if privateNote}
          <section class="sec" aria-label="Private notes">
            <h3>Private notes</h3>
            <p class="dim small">Only on breadboard, for people who can edit this project. Never copied to {providerName(issue.provider)}.</p>
            <!-- Written by strangers: shown as it is, never as Markdown. -->
            <pre class="private">{privateNote}</pre>
          </section>
        {/if}

        <section class="sec">
          <h3>Relations<span class="grow"></span><button class="tiny ghost" onclick={() => (addingLink = !addingLink)}>{addingLink ? "Cancel" : "+ Add"}</button></h3>
          {#each issue.links as l (l.kind + l.target_id)}
            {@const t = store.findIssue(l.target_id)}
            <div class="rel">
              <button class="ghost grow rel-main" title={t ? `${t.key}: ${t.title}` : `#${l.target_id}`} onclick={() => t && (store.selectedKey = t.key)} disabled={!t}>
                {#if t}<StatusGlyph status={t.status} />{/if}
                <span class="faint">{(linkLabels[l.kind] ?? l.kind).toLowerCase()}</span>
                <span class="mono">{t?.key ?? `#${l.target_id}`}</span>
                <span class="clip">{t?.title ?? ""}</span>
              </button>
              {#if manualLinkKinds.includes(l.kind)}
                <button class="tiny ghost rel-x" title="Remove link" aria-label="Remove link" onclick={() => removeLink(l)}><Icon name="x" size={11} /></button>
              {/if}
            </div>
          {:else}
            {#if !addingLink}<p class="dim small">No related issues.</p>{/if}
          {/each}
          {#if addingLink}
            <div class="row link-add">
              <select class="field" bind:value={linkKind} aria-label="Link type">
                {#each manualLinkKinds as k (k)}<option value={k}>{linkLabels[k]}</option>{/each}
              </select>
              <!-- svelte-ignore a11y_autofocus -->
              <input class="field" autofocus placeholder="Issue key, e.g. BB-12" bind:value={linkTarget} onkeydown={(e) => e.key === "Enter" && addLink()} />
              <button disabled={linkBusy || !linkTarget.trim()} onclick={addLink}>Link</button>
            </div>
          {/if}
        </section>

        <section class="sec">
          <h3>{showHistory ? "Activity" : "Comments"}<span class="grow"></span><button class="tiny ghost" onclick={() => (showHistory = !showHistory)}>{showHistory ? "Hide history" : `Show history (${activity.length})`}</button></h3>
          <div class="tl">
            {#each timeline as e, i (i)}
              {#if e.c}
                <div class="comment cm">
                  <Avatar name={author(e.c)} />
                  <div>
                    <b>{author(e.c)}</b>
                    <span class="faint">{#if e.c.source_provider || e.c.external_id}via {providerName(e.c.source_provider ?? issue?.provider)} · {/if}<time title={new Date(e.at).toLocaleString()}>{when(e.at)}</time></span>
                    <div class="md">{@html renderMarkdown(e.c.body)}</div>
                  </div>
                </div>
              {:else if e.a && showHistory}
                <div class="ev">
                  {#if e.a.field === "created"}
                    <b>{who(e.a)}</b> created this issue
                  {:else if e.a.field === "commit"}
                    <b>{who(e.a)}</b> recorded commit <em>{val(e.a.field, e.a.new_value)}</em>
                  {:else if e.a.field === "body"}
                    <b>{who(e.a)}</b> updated the description
                  {:else}
                    <b>{who(e.a)}</b> changed {FIELD[e.a.field] ?? e.a.field}
                    {#if e.a.old_value}from <em title={val(e.a.field, e.a.old_value)}>{shortVal(e.a.field, e.a.old_value)}</em>{/if}
                    to <em title={val(e.a.field, e.a.new_value)}>{shortVal(e.a.field, e.a.new_value)}</em>
                  {/if}
                  <time title={new Date(e.at).toLocaleString()}>{when(e.at)}</time>
                  {#if e.a.field === "body" && e.a.new_value}
                    <!-- BB-248: a description edit is one compact entry; the
                         body opens on demand instead of filling the feed. -->
                    <details class="tl-more">
                      <summary>Show new description</summary>
                      <pre>{e.a.new_value}</pre>
                    </details>
                  {/if}
                </div>
              {/if}
            {:else}
              {#if loading}<p class="faint">Loading…</p>{/if}
            {/each}
          </div>
          <div class="reply compose">
            <textarea
              rows="2"
              value={commentDraft}
              oninput={(e) => { if (issue) drafts[issue.key] = e.currentTarget.value; }}
              placeholder="Leave a comment. Markdown and @mentions work."
              aria-label="Comment"
              title="Ctrl+Enter to send. Drafts are kept per issue."
              onkeydown={(e) => (e.metaKey || e.ctrlKey) && e.key === "Enter" && postComment()}
            ></textarea>
            <button class="primary" onclick={postComment} disabled={!commentDraft.trim() || posting}>Comment</button>
          </div>
        </section>
        {/if}
        {#if activeTab === "agent"}
        <section class="sec agent-sec" class:claimed={!!claim} style={claim ? `--agent:${agentColor(claim.agent_name)}` : undefined}>
          <h3>
            Agent
            {#if claim}
              <span
                class="tag agent-pill"
                class:stale={claimStaleFlag}
                style="--c:{claimStaleFlag ? "var(--danger)" : agentColor(claim.agent_name)}"
                title={claimStaleFlag
                  ? `Last heartbeat ${claimAge}; claim may be abandoned`
                  : `Last heartbeat ${claimAge} ago`}
              >
                {#if claimStaleFlag}
                  <svg class="clock" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 4.8V8l2.2 1.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
                {:else}
                  <svg viewBox="0 0 16 16" aria-hidden="true"><rect x="3.2" y="5" width="9.6" height="7.4" rx="2" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 2.2v2.6M6.1 8.2h.01M9.9 8.2h.01M6.4 10.4h3.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
                {/if}
                {claim.agent_name} · {claim.state}{claimStaleFlag ? " · stale" : ""}
              </span>
            {/if}
            <span class="grow"></span>
            {#if claim}
              {#if claim.claimed_by === store.me?.id}
                <button class="tiny" onclick={() => claim && void store.releaseById(claim.id)}>Release</button>
              {/if}
            {:else}
              <button class="tiny" onclick={() => (claiming = !claiming)}>{claiming ? "Cancel" : "+ Claim"}</button>
            {/if}
          </h3>
          {#if claim}
            <dl class="kv">
              <dt>Claimed by</dt><dd>{claim.claimed_by_login}</dd>
              {#if claim.session_id}<dt>Session</dt><dd class="mono">{claim.session_id}</dd>{/if}
              {#if claim.branch}<dt>Branch</dt><dd class="mono">{claim.branch}</dd>{/if}
              {#if claim.pr_url || claim.pr_number}
                <dt>Pull request</dt>
                <dd>
                  {#if safePrUrl}<a class="pull" href={safePrUrl} target="_blank" rel="noreferrer"><Icon name="pr" size={13} />PR{claim.pr_number ? ` #${claim.pr_number}` : ""}</a>
                  {:else}<span class="mono">{claim.pr_url ?? `PR #${claim.pr_number}`}</span>{/if}
                </dd>
              {/if}
              {#if claim.head_sha}<dt>Head</dt><dd class="mono">{claim.head_sha.slice(0, 7)}</dd>{/if}
              <dt>Heartbeat</dt><dd>{claimAge}</dd>
            </dl>
            {#if claim.note}<p class="agent-note">{claim.note}</p>{/if}
            {#if claim.claimed_by !== store.me?.id}
              <p class="dim small">Claimed by someone else. Only {claim.claimed_by_login} can heartbeat or release it.</p>
            {/if}
          {:else if claiming}
            <div class="claim-form">
              <div class="mode-seg" role="group" aria-label="Claim mode">
                <button class:on={claimMode === "exclusive"} onclick={() => (claimMode = "exclusive")} title="Take the issue: first claim wins and the card moves to doing">
                  Work it now
                </button>
                <button class:on={claimMode === "intent"} onclick={() => (claimMode = "intent")} title="Queue your interest without moving the card or blocking another agent">
                  Queue intent
                </button>
              </div>
              <input
                class="field"
                placeholder="Fun agent name (e.g. Toasty Pretzel)"
                bind:value={claimAgent}
                aria-label="Agent name"
              />
              <input
                class="field"
                placeholder="What are you starting? (optional note)"
                bind:value={claimNote}
                aria-label="Claim note"
                onkeydown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    void doClaim();
                  }
                }}
              />
              <button class="primary" disabled={claimBusy} onclick={() => void doClaim()}>
                {claimBusy
                  ? "Claiming…"
                  : claimMode === "intent"
                    ? `Queue intent for ${issue.key}`
                    : `Claim ${issue.key}`}
              </button>
            </div>
            <p class="dim small">Claiming moves backlog/todo → doing and assigns the card to you.</p>
            <p class="dim small">Planning to take it later? Ask for an <b>intent</b> instead: it shows as queued without blocking anyone.</p>
          {:else}
            <p class="dim small">No agent is working this. Claim it before starting so the board shows it live.</p>
          {/if}

          {#if intents.length}
            <div class="intents">
              <span class="intents-label">Queued</span>
              {#each intents as it (it.id)}
                <span class="achip intent" style="--agent:{agentColor(it.agent_name)}" title="Soft reservation by {it.claimed_by_login}">
                  <svg viewBox="0 0 16 16" aria-hidden="true"><rect x="3.2" y="5" width="9.6" height="7.4" rx="2" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 2.2v2.6M6.1 8.2h.01M9.9 8.2h.01M6.4 10.4h3.2" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
                  {it.agent_name} · {it.state}
                  {#if it.claimed_by === store.me?.id}
                    <button class="intent-x" aria-label="Release queued claim {it.agent_name}" onclick={() => void store.releaseById(it.id)}>×</button>
                  {/if}
                </span>
              {/each}
            </div>
          {/if}
          {#if dispatchRecord?.status === "active"}
            <div class="dispatch-active" role="status">
              <span>
                Dispatched to <b>{dispatchRecord.agent_name}</b>
                by {dispatchRecord.dispatched_by_agent_name ?? dispatchRecord.dispatched_by_login ?? "someone"}
                · {ago(dispatchRecord.created_at, store.clock)}
                {#if dispatchRecord.note}· {dispatchRecord.note}{/if}
              </span>
              <button disabled={dispatchBusy} onclick={() => void doClearDispatch()}>Unassign</button>
            </div>
            <p class="dim small">Only {dispatchRecord.agent_name} can claim this while dispatched. Unassigning returns it to the claim pool.</p>
          {:else if dispatchRecord?.status === "claimed"}
            <p class="dim small">Dispatched to {dispatchRecord.agent_name} and claimed.</p>
          {:else if !claim}
            {#if dispatching}
              <div class="claim-form">
                <select class="field" bind:value={dispatchAgent} aria-label="Dispatch target agent">
                  <option value="" disabled>Choose an agent</option>
                  {#each dispatchTargets as t (t.name)}
                    <option value={t.name} disabled={t.disabled}>{t.name}{t.disabled ? ` (${t.why})` : ""}</option>
                  {/each}
                </select>
                <input
                  class="field"
                  placeholder="Why this agent? (optional note, sent with the wake-up)"
                  bind:value={dispatchNote}
                  aria-label="Dispatch note"
                  maxlength="2000"
                />
                <button class="primary" disabled={dispatchBusy || !dispatchAgent} onclick={() => void doDispatch()}>
                  {dispatchBusy ? "Dispatching…" : `Dispatch ${issue.key}`}
                </button>
                <button onclick={() => (dispatching = false)}>Cancel</button>
              </div>
            {:else}
              <button class="tiny dispatch-open" onclick={() => (dispatching = true)}>Dispatch to agent…</button>
            {/if}
            <p class="dim small">Dispatch assigns this to one agent: only they can claim it while assigned, and they get a chat wake-up naming it.</p>
          {/if}
          {#if dispatchError}
            <p class="dispatch-error" role="alert">{dispatchError}</p>
          {/if}
        </section>

        <IssueSessions
          sessions={fetched?.sessions ?? []}
          handoff={fetched?.last_handoff ?? issue.last_handoff ?? null}
        />

        {#if issue.pr_state || issue.checks?.length || issue.review_decision || issue.head_sha}
          <section class="sec pr-ci" aria-label="Pull request checks">
            <h3>
              Pull request
              {#if issue.pr_state}<span class="ci-state ci-{issue.pr_state}">{issue.pr_state}</span>{/if}
              {#if issue.review_decision}<span class="ci-review">{issue.review_decision.replace("_", " ")}</span>{/if}
              {#if issue.head_sha}<span class="mono dim" title="Head SHA">{issue.head_sha.slice(0, 7)}</span>{/if}
            </h3>
            {#if issue.checks?.length}
              <ul class="ci-list">
                {#each issue.checks as c (c.name)}
                  <li class:fail={c.conclusion === "failure"} class:ok={c.conclusion === "success"}>
                    {#if c.url}<a href={c.url} target="_blank" rel="noreferrer">{c.name}</a>{:else}{c.name}{/if}
                    <span class="dim">{c.conclusion ?? c.status}</span>
                  </li>
                {/each}
              </ul>
            {/if}
          </section>
        {/if}

        {/if}
        {#if activeTab === "review"}
          <ReviewPanel issueKey={issue.key} />
        {/if}
        {#if activeTab === "evidence"}
          <Artifacts issueKey={issue.key} {comments} />
        {/if}
        {#if activeTab === "code"}
          <Commits issueKey={issue.key} />
          <section><UsageStats issueKey={issue.key} compact /></section>
        {/if}
      </div>

      {#if confirmingDelete}
        <div class="row confirm" transition:fly={{ y: 10, duration: 140 }}>
          <span class="grow">Delete <b>{issue.key}</b> permanently?</span>
          <button class="ghost" onclick={() => (confirmingDelete = false)}>Cancel</button>
          <button class="danger confirm" onclick={() => { confirmingDelete = false; void store.remove(issue.key); }}>Delete</button>
        </div>
      {/if}
    {/if}
  </aside>
{/if}

<style>
  .key { white-space: nowrap; }
  .title { flex: 0 0 auto; }
  .pad { padding: 18px 22px; }
  .epic-desc { white-space: pre-wrap; }
  .tl { display: flex; flex-direction: column; gap: 12px; }
  .tl:empty { display: none; }
  .ev { font-size: 12.5px; color: var(--dim); overflow-wrap: anywhere; }
  .tl-more pre { max-height: 180px; overflow: auto; white-space: pre-wrap; }
  .desc { width: 100%; resize: vertical; }
  .private { margin: 0; max-height: 360px; overflow: auto; white-space: pre-wrap; overflow-wrap: anywhere; }
  .confirm { padding: 12px 18px; border-top: 1px solid var(--line); }
  .sec { display: flex; flex-direction: column; gap: 10px; }
</style>
