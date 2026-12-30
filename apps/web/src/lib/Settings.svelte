<script lang="ts">
  import { onMount } from "svelte";
  import type {
    AutomationRunRecord,
    AutomationSetting,
    Connections,
    GitHubRepo,
    GitProvider,
    ImportResult,
    NotificationPrefs,
    Project,
    ProjectShare,
    ProjectInvite,
  } from "@breadboard/api-client";
  import { ago, api, errMsg, store } from "./store.svelte";
  import { STATUSES } from "@breadboard/api-client";
  import Ring from "./ui/Ring.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import Icon from "./ui/Icon.svelte";
  import { projectColor } from "./ui/colors";

  let loading = $state(true);
  let busy = $state(false);
  let prefs = $state<NotificationPrefs | null>(null);
  // BB-164 automation triggers. All disabled by default server-side; this
  // section only ever reflects and saves those settings rows.
  let autoSettings = $state<AutomationSetting[]>([]);
  let autoRuns = $state<AutomationRunRecord[]>([]);
  let autoBusy = $state<string | null>(null);
  let autoError = $state<string | null>(null);
  let connections = $state<Connections | null>(null);
  let ghRepos = $state<GitHubRepo[]>([]);
  let projectFilter = $state("");
  let repoFilter = $state("");
  let stab = $state("connections");
  const STABS = [["connections","Connections","How breadboard signs in and syncs"],["projects","Projects","Names, repositories and who can see them"],["repos","Synced repos","Repositories mirrored into projects"],["cycles","Cycles","Time boxes and releases"],["epics","Epics","Larger bodies of work across cycles"],["import","Import","Turn a markdown outline into issues"],["notifications","Notifications","What is worth interrupting you for"],["automation","Automation","Agent triggers, all off by default"]] as const;
  const stabMeta = $derived(STABS.find((s) => s[0] === stab) ?? STABS[0]);
  let epicKey = $state("");
  let epicTitle = $state("");
  let epicBusy = $state(false);
  let showArchivedEpics = $state(false);
  let confirmEpic = $state<number | null>(null);
  const epicsShown = $derived(store.epics.filter((e) => showArchivedEpics || !e.archived));
  const archivedEpics = $derived(store.epics.filter((e) => e.archived).length);
  async function epicRun(fn: () => Promise<unknown>) {
    epicBusy = true;
    try { await fn(); store.epics = await api.listEpics(); }
    catch (e) { store.flash(errMsg(e)); }
    finally { epicBusy = false; }
  }
  const createEpic = () => void epicRun(async () => {
    await api.createEpic({ key: epicKey.trim().toUpperCase(), title: epicTitle.trim() });
    store.info(`Created epic ${epicKey.trim().toUpperCase()}`);
    epicKey = ""; epicTitle = "";
  });

  // share dialog
  let shareProject = $state<Project | null>(null);
  let shares = $state<ProjectShare[]>([]);
  let shareLogin = $state("");
  let shareRole = $state<"editor" | "viewer">("editor");
  let shareBusy = $state(false);
  let shareError = $state<string | null>(null);
  let invites = $state<ProjectInvite[]>([]);
  let inviteRole = $state<"editor" | "viewer">("editor");
  /** The link just made. It cannot be shown again after this. */
  let inviteUrl = $state<string | null>(null);
  let inviteCopied = $state(false);
  let inviteError = $state<string | null>(null);
  const ownsShared = $derived(!!shareProject && shareProject.owner_id === store.me?.id);

  // GitHub first-run repository picker
  let selectedRepos = $state<string[]>([]);
  let pickerDismissed = $state(false);
  let connectBusy = $state(false);
  let connectErrors = $state<string[]>([]);

  const filteredProjects = $derived.by(() => {
    const q = projectFilter.trim().toLowerCase();
    if (!q) return store.projects;
    return store.projects.filter(
      (p) =>
        p.key.toLowerCase().includes(q) ||
        p.name.toLowerCase().includes(q) ||
        (p.forgejo_repo ?? "").toLowerCase().includes(q),
    );
  });

  const filteredRepos = $derived.by(() => {
    const q = repoFilter.trim().toLowerCase();
    if (!q) return store.repos;
    return store.repos.filter(
      (r) => r.repo.toLowerCase().includes(q) || (r.project_key ?? "").toLowerCase().includes(q),
    );
  });

  // new project form
  let npKey = $state("");
  let npName = $state("");
  let npRepo = $state("");
  let npProvider = $state<GitProvider>("forgejo");
  let npVisibility = $state<"private" | "public">("private");

  // add repo form
  let arRepo = $state("");
  let arKey = $state("");
  let arName = $state("");
  let arProvider = $state<GitProvider>("forgejo");

  // new cycle form
  let ncName = $state("");
  let ncStart = $state("");
  let ncEnd = $state("");
  let ncProjects = $state<number[]>([]);

  // markdown import
  let imProject = $state("");
  let imMarkdown = $state("");
  let imBusy = $state(false);
  let imRepair = $state(false);
  let imResult = $state<ImportResult | null>(null);
  let imError = $state<string | null>(null);

  function cycleCounts(id: number) {
    const all = store.issues.filter((i) => i.cycle_id === id);
    return { total: all.length, done: all.filter((i) => i.status === "done").length };
  }

  async function refreshConnections() {
    try {
      connections = await api.connections();
      ghRepos = connections.github.connected
        ? await api.listGitHubRepos().catch(() => [])
        : [];
    } catch (e) {
      store.flash(e instanceof Error ? e.message : String(e));
    }
  }

  onMount(() => {
    Promise.all([
      store.loadSettings(),
      api.getNotificationPrefs().then((p) => (prefs = p)),
      loadAutomation(),
      refreshConnections(),
    ]).finally(() => (loading = false));
  });

  async function loadAutomation() {
    try {
      const [settings, runs] = await Promise.all([
        api.getAutomationSettings(),
        api.getAutomationRuns(50),
      ]);
      autoSettings = settings;
      autoRuns = runs;
    } catch (e) {
      autoError = errMsg(e);
    }
  }

  async function saveAutoSetting(key: string) {
    const row = autoSettings.find((s2) => s2.key === key);
    if (!row) return;
    autoBusy = key;
    autoError = null;
    try {
      const updated = await api.setAutomationSetting(key, {
        enabled: row.enabled,
        owner: row.owner.trim(),
        cooldown_mins: Math.max(0, Math.round(row.cooldown_mins) || 0),
        max_runs_per_day: Math.max(0, Math.round(row.max_runs_per_day) || 0),
      });
      autoSettings = autoSettings.map((s2) => (s2.key === key ? { ...s2, ...updated } : s2));
      autoRuns = await api.getAutomationRuns(50).catch(() => autoRuns);
    } catch (e) {
      autoError = errMsg(e);
      await loadAutomation().catch(() => {});
    } finally {
      autoBusy = null;
    }
  }

  function autoCapNote(s2: AutomationSetting): string {
    if (!s2.enabled) return "off: nothing runs";
    const cap = s2.max_runs_per_day > 0 ? `, cap ${s2.max_runs_per_day}/day` : ", no daily cap";
    const last = s2.last_run_at ? `, last run ${ago(s2.last_run_at)}` : "";
    const capped = s2.max_runs_per_day > 0 && s2.runs_today >= s2.max_runs_per_day;
    return `on: ${s2.runs_today} run${s2.runs_today === 1 ? "" : "s"} today${cap}${last}${capped ? " (cap reached: stopped)" : ""}`;
  }

  async function savePrefs() {
    if (!prefs) return;
    try {
      prefs = await api.setNotificationPrefs(prefs);
    } catch (e) {
      store.flash(e instanceof Error ? e.message : String(e));
    }
  }

  async function run(fn: () => Promise<unknown>) {
    busy = true;
    try {
      await fn();
      await store.loadSettings();
    } catch (e) {
      store.flash(e instanceof Error ? e.message : String(e));
    } finally {
      busy = false;
    }
  }

  const createProject = () =>
    run(async () => {
      await api.createProject({
        key: npKey.trim().toUpperCase(),
        name: npName.trim(),
        forgejo_repo: npRepo.trim() || undefined,
        provider: npProvider,
        visibility: npVisibility,
      });
      npKey = "";
      npName = "";
      npRepo = "";
      npVisibility = "private";
    });

  const rename = (id: number, name: string) =>
    run(() => api.updateProject(id, { name }));

  const toggleArchive = (id: number, archived: boolean) =>
    run(() => api.updateProject(id, { archived }));

  const setProjectRepo = (id: number, forgejo_repo: string, provider: GitProvider) =>
    run(() => api.updateProject(id, { forgejo_repo: forgejo_repo.trim() || null, provider }));

  const setVisibility = (id: number, visibility: "public" | "private") =>
    run(() => api.updateProject(id, { visibility }));

  const addRepo = () =>
    run(async () => {
      await api.addRepo(
        arRepo.trim(),
        arKey.trim().toUpperCase(),
        arName.trim() || undefined,
        arProvider,
      );
      arRepo = "";
      arKey = "";
      arName = "";
      await refreshConnections();
    });

  const removeRepo = (repo: string, provider: GitProvider) =>
    run(() => api.removeRepo(repo, provider));

  async function openShare(p: Project) {
    shareProject = p;
    shareError = null;
    shareLogin = "";
    invites = [];
    inviteUrl = null;
    inviteError = null;
    try {
      shares = await api.listShares(p.id);
      if (p.owner_id === store.me?.id) invites = await api.listInvites(p.id);
    } catch (e) {
      shares = [];
      shareError = e instanceof Error ? e.message : String(e);
    }
  }

  function closeShare() {
    shareProject = null;
    shares = [];
    shareLogin = "";
    shareError = null;
    invites = [];
    inviteUrl = null;
  }

  async function createInvite() {
    if (!shareProject) return;
    shareBusy = true;
    inviteError = null;
    try {
      const made = await api.createInvite(shareProject.id, inviteRole);
      inviteUrl = made.url;
      inviteCopied = false;
      invites = await api.listInvites(shareProject.id);
    } catch (e) {
      inviteError = e instanceof Error ? e.message : String(e);
    } finally {
      shareBusy = false;
    }
  }

  async function copyInvite(field: HTMLInputElement | null) {
    if (!inviteUrl) return;
    try {
      await navigator.clipboard.writeText(inviteUrl);
      inviteCopied = true;
    } catch {
      // Clipboard refused: select it so it can be copied by hand.
      field?.focus();
      field?.select();
    }
  }

  async function cancelInvite(invite: ProjectInvite) {
    if (!shareProject) return;
    shareBusy = true;
    inviteError = null;
    // Whatever the answer, the link on screen may be this one.
    inviteUrl = null;
    try {
      await api.revokeInvite(shareProject.id, invite.id);
    } catch (e) {
      inviteError = e instanceof Error ? e.message : String(e);
    }
    try {
      [invites, shares] = await Promise.all([
        api.listInvites(shareProject.id),
        api.listShares(shareProject.id),
      ]);
    } catch (e) {
      inviteError = e instanceof Error ? e.message : String(e);
    } finally {
      shareBusy = false;
    }
  }

  const inviteEnds = (at: string) =>
    new Date(at).toLocaleDateString(undefined, { day: "numeric", month: "short" });

  async function addShare() {
    if (!shareProject || !shareLogin.trim()) return;
    shareBusy = true;
    shareError = null;
    try {
      await api.addShare(shareProject.id, shareLogin.trim(), shareRole);
      shares = await api.listShares(shareProject.id);
      shareLogin = "";
      await store.loadSettings();
    } catch (e) {
      shareError = e instanceof Error ? e.message : String(e);
    } finally {
      shareBusy = false;
    }
  }

  async function changeShareRole(member: ProjectShare, role: "editor" | "viewer") {
    if (!shareProject) return;
    shareBusy = true;
    shareError = null;
    try {
      await api.updateShare(shareProject.id, member.user_id, role);
      shares = await api.listShares(shareProject.id);
    } catch (e) {
      shareError = e instanceof Error ? e.message : String(e);
    } finally {
      shareBusy = false;
    }
  }

  async function removeShare(member: ProjectShare) {
    if (!shareProject) return;
    shareBusy = true;
    shareError = null;
    try {
      await api.removeShare(shareProject.id, member.user_id);
      shares = await api.listShares(shareProject.id);
      await store.loadSettings();
    } catch (e) {
      shareError = e instanceof Error ? e.message : String(e);
    } finally {
      shareBusy = false;
    }
  }

  async function disconnectGitHub() {
    if (!confirm("Disconnect GitHub sign-in? Your synced repos stay enabled until the app is uninstalled on GitHub.")) return;
    await run(async () => {
      await api.githubDisconnect();
      await refreshConnections();
    });
  }

  function providerLabel(provider: GitProvider) {
    return provider === "github" ? "GitHub" : "Forgejo";
  }

  const githubRepos = $derived(
    arProvider === "github" ? ghRepos.map((r) => r.full_name) : [],
  );

  function suggestKey(repo: string, used: Set<string>) {
    const raw = (repo.split("/").pop() ?? repo).replace(/[^A-Za-z0-9]/g, "").toUpperCase();
    const base = (raw || "REPO").slice(0, 8);
    let candidate = base;
    let n = 2;
    while (used.has(candidate)) {
      const suffix = String(n);
      candidate = base.slice(0, Math.max(1, 8 - suffix.length)) + suffix;
      n++;
    }
    used.add(candidate);
    return candidate;
  }

  const pickerRows = $derived.by(() => {
    if (!connections?.github.connected) return [];
    const linked = new Set(
      store.repos.filter((r) => r.provider === "github").map((r) => r.repo),
    );
    const used = new Set(store.projects.map((p) => p.key));
    return ghRepos
      .filter((r) => !linked.has(r.full_name))
      .map((r) => ({
        ...r,
        key: suggestKey(r.full_name, used),
        suggestedName: r.full_name.split("/").pop() ?? r.full_name,
      }));
  });

  const allPicked = $derived(
    pickerRows.length > 0 && selectedRepos.length === pickerRows.length,
  );

  function toggleRepo(repo: string) {
    selectedRepos = selectedRepos.includes(repo)
      ? selectedRepos.filter((r) => r !== repo)
      : [...selectedRepos, repo];
  }

  function toggleAllRepos() {
    selectedRepos = allPicked ? [] : pickerRows.map((r) => r.full_name);
  }

  async function connectSelected() {
    const rows = pickerRows.filter((r) => selectedRepos.includes(r.full_name));
    if (!rows.length) return;
    connectBusy = true;
    connectErrors = [];
    try {
      const result = await api.connectGithub(
        rows.map((r) => ({ repo: r.full_name, key: r.key, name: r.suggestedName })),
      );
      connectErrors = result.errors;
      selectedRepos = [];
      await store.loadSettings();
      await refreshConnections();
      if (!result.errors.length) store.info(`Connected ${result.connected.length} GitHub repo(s).`);
    } catch (e) {
      connectErrors = [e instanceof Error ? e.message : String(e)];
    } finally {
      connectBusy = false;
    }
  }

  const syncNow = () =>
    run(async () => {
      await api.reconcile();
      store.info("Sync queued. Changes from Forgejo will appear shortly.");
    });

  const createCycle = () =>
    run(async () => {
      await api.createCycle({ name: ncName.trim(), starts_on: ncStart, ends_on: ncEnd, project_ids: ncProjects });
      ncName = "";
      ncStart = "";
      ncEnd = "";
      ncProjects = [];
    });

  async function updateCycleProjects(id: number, project_ids: number[]) {
    busy = true;
    try {
      await api.updateCycle(id, { project_ids });
      await store.loadSettings();
    } catch (e) {
      // Keep the UI aligned with the persisted selection when a write is rejected.
      await store.loadSettings();
      store.flash(e instanceof Error ? e.message : String(e));
    } finally {
      busy = false;
    }
  }

  const toggleCycle = (id: number, closed: boolean) =>
    run(() => (closed ? api.startCycle(id) : api.endCycle(id)));

  async function runImport(dryRun: boolean) {
    if (!imProject || !imMarkdown.trim()) return;
    imBusy = true;
    imError = null;
    try {
      imResult = await api.importMarkdown({ project: imProject, markdown: imMarkdown, dry_run: dryRun, repair: imRepair });
      if (!dryRun && imResult.pending_writebacks.length) {
        imError = `Import completed locally, but ${imResult.pending_writebacks.length} Forgejo writeback(s) failed.`;
        await store.loadAll();
      }
      if (!dryRun && !imResult.pending_writebacks.length) {
        imMarkdown = "";
        await store.loadAll();
      }
    } catch (e) {
      imError = e instanceof Error ? e.message : String(e);
      imResult = null;
    } finally {
      imBusy = false;
    }
  }
</script>

{#snippet projectToggles(picked: number[], change: (ids: number[]) => void)}
  <span class="row toggles">
    {#each store.projects.filter((p) => !p.archived) as p (p.id)}
      <button class="tiny" class:on={picked.includes(p.id)} aria-pressed={picked.includes(p.id)} disabled={busy} onclick={() => change(picked.includes(p.id) ? picked.filter((x) => x !== p.id) : [...picked, p.id])}>{p.key}</button>
    {/each}
  </span>
{/snippet}

<div class="wrap">
  {#if loading}
    <p class="pad faint">Loading…</p>
  {:else}
    <div class="settings">
      <nav class="stabs" aria-label="Settings sections">
        {#each STABS as st (st[0])}
          <button class:on={stab === st[0]} aria-current={stab === st[0] ? "page" : undefined} onclick={() => (stab = st[0])}>{st[1]}</button>
        {/each}
      </nav>
      <div class="spane">
        <div class="scol">
          <div><h2>{stabMeta[1]}</h2><p class="faint">{stabMeta[2]}</p></div>
    {#if stab === "connections"}
    <section class="sbox">
      <div class="srow conn-row">
        <span class="logo-tile">GH</span>
        <div class="grow">
          <b>GitHub</b>
          <div class="faint">
            {#if connections?.github.connected}@{connections.github.login}{#if connections.github_installations.length} · App installed for {connections.github_installations.map((i) => i.account_login).join(", ")} · {ghRepos.length} repositories available{:else} · App not installed yet{/if}{:else}Sign in with GitHub to sync your own repos.{/if}
          </div>
        </div>
        <span class="tag" style="--c:{connections?.github.connected ? "var(--ok)" : "var(--faint)"}">{connections?.github.connected ? "Connected" : connections?.github_configured ? "Not connected" : "Not configured"}</span>
        {#if connections?.github.connected}
          <a href="/auth/github/install?next=/settings">{connections.github_installations.length ? "Add installation" : "Install app"}</a>
          <a href="https://github.com/settings/installations" target="_blank" rel="noreferrer">Manage on GitHub</a>
          <button class="danger" disabled={busy} onclick={disconnectGitHub}>Disconnect</button>
        {:else if connections?.github_configured}
          <a class="btn primary" href="/auth/github/login?next=/settings">Connect GitHub</a>
        {/if}
      </div>
      <div class="srow conn-row">
        <span class="logo-tile" style="--c:var(--accent)">FJ</span>
        <div class="grow">
          <b>git.breadway.dev</b>
          <div class="faint">{#if connections?.forgejo.connected}@{connections.forgejo.login}{:else}Forgejo issues still sync through the service token.{/if}</div>
        </div>
        <span class="tag" style="--c:{connections?.forgejo.connected ? "var(--ok)" : "var(--faint)"}">{connections?.forgejo.connected ? "Connected" : "Not connected"}</span>
        {#if connections?.forgejo_configured}<a class="btn" href="/auth/login?next=/settings">Reconnect</a>{/if}
      </div>
    </section>

    {#if pickerRows.length && !pickerDismissed}
      <section class="sbox">
        <header><h3>Choose GitHub repositories</h3><span class="grow"></span><span class="tag">{pickerRows.length} available</span></header>
        <div class="sform">
          <p class="faint">The GitHub App can see these repositories. Each one you pick gets its own private project.</p>
          <label class="row"><input type="checkbox" checked={allPicked} onchange={toggleAllRepos} /> Select all</label>
          {#each pickerRows as r (r.full_name)}
            <label class="row"><input type="checkbox" checked={selectedRepos.includes(r.full_name)} onchange={() => toggleRepo(r.full_name)} /> <span class="mono">{r.full_name}</span>{#if r.private}<span class="tag">private</span>{/if}<span class="faint">{r.key}</span></label>
          {/each}
          <div class="row">
            <button class="primary" disabled={connectBusy || !selectedRepos.length} onclick={connectSelected}>Connect {selectedRepos.length || ""} selected</button>
            <button class="ghost" onclick={() => (pickerDismissed = true)}>Not now</button>
            <span class="faint">You can connect more repos later.</span>
          </div>
          {#each connectErrors as error}<p class="err">{error}</p>{/each}
        </div>
      </section>
    {/if}
    {/if}
    {#if stab === "projects"}
    <section class="sbox">
      <header><h3>{filteredProjects.length} of {store.projects.length} projects</h3><span class="grow"></span><input type="search" placeholder="Filter projects" aria-label="Filter projects" bind:value={projectFilter} /></header>
      {#each filteredProjects as p (p.id)}
        <div class="srow" class:off={p.archived}>
          <span class="pj lg" style="--c:{projectColor(p.key)}">{p.key[0]}</span>
          <div class="sname">
            <input class="bare strong" aria-label="Name" value={p.name} onblur={(e) => e.currentTarget.value.trim() && e.currentTarget.value !== p.name && rename(p.id, e.currentTarget.value.trim())} />
            <span class="faint mono">{p.key}{p.owner_id === store.me?.id ? " · you" : ""}{p.member_count > 0 ? ` +${p.member_count} shared` : ""}{p.archived ? " · archived" : ""}</span>
          </div>
          <input class="repo" aria-label="Repo" placeholder="owner/name" value={p.forgejo_repo ?? ""} onblur={(e) => e.currentTarget.value.trim() !== (p.forgejo_repo ?? "") && setProjectRepo(p.id, e.currentTarget.value, p.provider)} />
          <select value={p.provider} aria-label="Repo host" onchange={(e) => setProjectRepo(p.id, p.forgejo_repo ?? "", e.currentTarget.value as GitProvider)}>
            <option value="forgejo">Forgejo</option>
            <option value="github">GitHub</option>
          </select>
          <select value={p.visibility} aria-label="Project visibility" onchange={(e) => setVisibility(p.id, e.currentTarget.value as "public" | "private")}>
            <option value="private">Private</option>
            <option value="public">Public</option>
          </select>
          <button class="tiny" disabled={busy} onclick={() => openShare(p)}>Share</button>
          <button class="tiny ghost" disabled={busy} onclick={() => toggleArchive(p.id, !p.archived)}>{p.archived ? "Unarchive" : "Archive"}</button>
        </div>
      {:else}
        <div class="srow faint">No projects match.</div>
      {/each}
    </section>
    <section class="sbox">
      <header><h3>Add a project</h3></header>
      <div class="sform">
        <div class="fields">
          <label class="field"><span>Key</span><input placeholder="KEY" bind:value={npKey} maxlength="8" /></label>
          <label class="field"><span>Name</span><input placeholder="Name" bind:value={npName} /></label>
          <label class="field"><span>Repository (optional)</span><input placeholder="owner/name" bind:value={npRepo} /></label>
          <label class="field"><span>Host</span><select bind:value={npProvider} aria-label="Repo host"><option value="forgejo">Forgejo</option><option value="github">GitHub</option></select></label>
          <label class="field"><span>Visibility</span><select bind:value={npVisibility} aria-label="Project visibility"><option value="private">Private</option><option value="public">Public</option></select></label>
        </div>
        <div class="row">
          <button class="primary" disabled={busy || !npKey.trim() || !npName.trim()} onclick={createProject}>Add project</button>
          <span class="faint">Private by default. Write <code>github:owner/name</code> or <code>forgejo:owner/name</code> to set the host.</span>
        </div>
      </div>
    </section>
    {/if}
    {#if stab === "repos"}
    <section class="sbox">
      <header><h3>Repositories</h3><span class="grow"></span><input type="search" placeholder="Filter repos" aria-label="Filter repos" bind:value={repoFilter} /><button disabled={busy} onclick={syncNow}>Sync now</button></header>
      {#each filteredRepos as r (r.provider + ":" + r.repo)}
        <div class="srow" class:off={!r.enabled}>
          <span class="dot" style="--c:{r.enabled ? "var(--ok)" : "var(--faint)"}"></span>
          <div class="grow">
            <b>{r.repo}</b>
            <div class="faint">{providerLabel(r.provider)} · project {r.project_key ?? "-"} · synced {r.last_synced_at ? ago(r.last_synced_at) : "never"}</div>
          </div>
          <span class="tag">{r.enabled ? "enabled" : "disabled"}</span>
          {#if r.enabled}<button class="tiny ghost" disabled={busy} onclick={() => removeRepo(r.repo, r.provider)}>Disable</button>{/if}
        </div>
      {:else}
        <div class="srow faint">{store.repos.length ? "No repos match." : "No repos synced yet."}</div>
      {/each}
    </section>
    <section class="sbox">
      <header><h3>Add and sync a repo</h3></header>
      <div class="sform">
        <div class="fields">
          <label class="field"><span>Host</span><select bind:value={arProvider} aria-label="Repo host"><option value="forgejo">Forgejo</option><option value="github">GitHub</option></select></label>
          <label class="field"><span>Repository</span><input placeholder="owner/name or github:owner/name" bind:value={arRepo} list={arProvider === "github" ? "github-repos" : undefined} /></label>
          <label class="field"><span>Key</span><input placeholder="KEY" bind:value={arKey} maxlength="8" /></label>
          <label class="field"><span>Display name (optional)</span><input bind:value={arName} /></label>
        </div>
        <datalist id="github-repos">{#each githubRepos as repo (repo)}<option value={repo}></option>{/each}</datalist>
        <div class="row"><button class="primary" disabled={busy || !arRepo.includes("/") || !arKey.trim()} onclick={addRepo}>Add and sync</button></div>
        <p class="faint">Webhooks: <code>{store.serverBase}/webhooks/forgejo</code> and <code>{store.serverBase}/webhooks/github</code>. Private GitHub repos are read with the App token.{#if arProvider === "github" && !connections?.github.connected} Connect GitHub first.{/if}</p>
      </div>
    </section>
    {/if}
    {#if stab === "cycles"}
    <section class="sbox">
      <header><h3>Cycles and releases</h3></header>
      {#each store.cycles as c (c.id)}
        {@const counts = cycleCounts(c.id)}
        <div class="srow cycle-row" class:off={c.closed}>
          <Ring done={counts.done} total={counts.total} size={30} />
          <div class="grow">
            <b>{c.name}</b>
            <div class="faint">{c.starts_on} to {c.ends_on} · {counts.done}/{counts.total} done · {c.closed ? "closed" : "open"}</div>
          </div>
          <span class="faint">Default for</span>
          {@render projectToggles(c.project_ids, (ids) => void updateCycleProjects(c.id, ids))}
          <button class="tiny" disabled={busy} onclick={() => toggleCycle(c.id, c.closed)}>{c.closed ? "Reopen" : "Close and archive"}</button>
        </div>
      {:else}
        <div class="srow faint">No cycles yet.</div>
      {/each}
    </section>
    <section class="sbox">
      <header><h3>New cycle</h3></header>
      <div class="sform">
        <div class="fields">
          <label class="field"><span>Name</span><input placeholder="e.g. BOS 0.6.2" bind:value={ncName} /></label>
          <label class="field"><span>Starts</span><input type="date" bind:value={ncStart} /></label>
          <label class="field"><span>Ends</span><input type="date" bind:value={ncEnd} /></label>
        </div>
        <div class="row"><span class="faint">Default for</span>{@render projectToggles(ncProjects, (ids) => (ncProjects = ids))}</div>
        <div class="row">
          <button class="primary" disabled={busy || !ncName.trim() || !ncStart || !ncEnd} onclick={createCycle}>Add cycle</button>
          <span class="faint">New issues in those projects default to this cycle. Closing one archives its done issues off the board.</span>
        </div>
      </div>
    </section>
    {/if}
    {#if stab === "epics"}
    <section class="sbox">
      <header><h3>Epics</h3><span class="grow"></span>{#if archivedEpics}<button class="tiny" onclick={() => (showArchivedEpics = !showArchivedEpics)}>{showArchivedEpics ? "Hide" : "Show"} {archivedEpics} archived</button>{/if}</header>
      {#each epicsShown as e (e.id)}
        {@const all = store.issues.filter((i) => i.epic_id === e.id && i.type !== "pr")}
        <div class="srow epic-row" class:off={e.archived}>
          <span class="tag">{e.key}</span>
          <div class="sname grow">
            <input class="bare strong epic-title" aria-label="Epic title" value={e.title} onchange={(ev) => { const t = ev.currentTarget.value.trim(); if (t && t !== e.title) void epicRun(() => api.updateEpic(e.id, { title: t })); }} />
            <span class="faint">{e.description ?? ""}{e.archived ? " archived" : ""}</span>
          </div>
          <div class="meter">
            <div class="bar">{#each STATUSES as st (st)}{@const n = all.filter((i) => i.status === st).length}{#if n}<i style="flex:{n};background:var(--{st})"></i>{/if}{/each}</div>
            <span class="faint">{all.filter((i) => i.status === "done").length}/{all.length} done</span>
          </div>
          <button class="tiny" disabled={epicBusy} onclick={() => { store.setOnlyFilter("epics", e.id); store.view = "board"; }}>Show on board</button>
          <button class="tiny ghost" disabled={epicBusy} onclick={() => void epicRun(() => api.updateEpic(e.id, { archived: !e.archived }))}>{e.archived ? "Unarchive" : "Archive"}</button>
          {#if confirmEpic === e.id}
            <span class="faint">Delete {e.key}? Its issues stay, unlinked.</span>
            <button class="tiny ghost" onclick={() => (confirmEpic = null)}>Cancel</button>
            <button class="tiny danger" onclick={() => { confirmEpic = null; void epicRun(() => api.deleteEpic(e.id)); }}>Delete</button>
          {:else}
            <button class="tiny ghost danger" onclick={() => (confirmEpic = e.id)}>Delete</button>
          {/if}
        </div>
      {:else}
        <div class="srow faint">No epics yet. Add one below, then set it from an issue.</div>
      {/each}
    </section>
    <section class="sbox">
      <header><h3>New epic</h3></header>
      <div class="sform">
        <div class="fields">
          <label class="field"><span>Key</span><input placeholder="KEY" bind:value={epicKey} maxlength="12" aria-label="New epic key" /></label>
          <label class="field"><span>Title</span><input placeholder="Epic title" bind:value={epicTitle} aria-label="New epic title" onkeydown={(ev) => ev.key === "Enter" && epicKey.trim() && epicTitle.trim() && createEpic()} /></label>
        </div>
        <div class="row"><button class="primary" disabled={epicBusy || !epicKey.trim() || !epicTitle.trim()} onclick={createEpic}>New epic</button></div>
      </div>
    </section>
    {/if}
    {#if stab === "import"}
    <section class="sbox">
      <header><h3>Markdown outline</h3></header>
      <div class="sform">
      <label class="row"><input type="checkbox" bind:checked={imRepair} /> Repair existing unlinked cards (dry-run first)</label>
      <p class="faint">
        Paste an outline; "##" headings become epics and "- [ ]" / "- [x]" items become issues,
        filed under the project you pick.
      </p>
      <div class="row">
        <select bind:value={imProject}>
          <option value="">Select project…</option>
          {#each store.projects as p (p.id)}<option value={p.key}>{p.key} · {p.name}</option>{/each}
        </select>
      </div>
      <textarea
        class="import-area"
        rows="8"
        bind:value={imMarkdown}
        placeholder={"## Epic title\n- [ ] An issue\n- [x] A done issue"}
      ></textarea>
      <div class="row">
        <button disabled={imBusy || !imProject || !imMarkdown.trim()} onclick={() => runImport(true)}>
          Preview (dry run)
        </button>
        <button
          class="primary"
          disabled={imBusy || !imProject || !imMarkdown.trim()}
          onclick={() => runImport(false)}
        >
          Import
        </button>
      </div>
      {#if imError}
        <p class="err">{imError}</p>
      {/if}
      {#if imResult}
        <p class="faint">
          {imResult.epics_created.length} epic(s), {imResult.issues_created.length} issue(s)
          {imResult.skipped.length ? `, ${imResult.skipped.length} skipped` : ""}
        </p>
        {#if imResult.epics_created.length}<p class="faint">Epics: {imResult.epics_created.join(", ")}</p>{/if}
        {#if imResult.issues_created.length}<p class="faint">Issues: {imResult.issues_created.join(", ")}</p>{/if}
        {#if imResult.skipped.length}<p class="faint">Skipped: {imResult.skipped.join(", ")}</p>{/if}
        {#if imResult.remote_would_create.length}<p class="faint">Would create remotely: {imResult.remote_would_create.join(", ")}</p>{/if}
        {#each imResult.pending_writebacks as pending}<p class="error">Writeback pending for {pending.key}: {pending.error}</p>{/each}
      {/if}
      </div>
    </section>

    {/if}
    {#if stab === "notifications" && prefs}
    <section class="sbox">
      <header><h3>Notify me</h3></header>
      <div class="srow">
        <div class="grow"><b>Assignments</b><div class="faint">When an issue is assigned to me</div></div>
        <input type="checkbox" aria-label="When an issue is assigned to me" bind:checked={prefs.assigned} onchange={savePrefs} />
      </div>
      <div class="srow">
        <div class="grow"><b>Mentions</b><div class="faint">When I'm @mentioned in a comment or description</div></div>
        <input type="checkbox" aria-label="When I'm @mentioned in a comment or description" bind:checked={prefs.mention} onchange={savePrefs} />
      </div>
      <div class="srow">
        <div class="grow"><b>Cycles</b><div class="faint">When a cycle I have issues in starts or ends</div></div>
        <input type="checkbox" aria-label="When a cycle I have issues in starts or ends" bind:checked={prefs.cycle} onchange={savePrefs} />
      </div>
      <div class="srow">
        <div class="grow"><b>Approval asks</b><div class="faint">Gotify pings for urgent and incident approval asks</div></div>
        <input type="checkbox" aria-label="Gotify pings for urgent and incident approval asks" bind:checked={prefs.approvals} onchange={savePrefs} />
      </div>
    </section>
    <p class="faint">Desktop pop-ups use browser notification permission. On the bread desktop, run <code>modules/breadboard.lua</code> in breadd.</p>
    {/if}
    {#if stab === "automation"}
    <section class="sbox">
      <header><h3>Triggers</h3></header>
      {#if autoError}<div class="srow"><p class="err auto-error" role="alert">{autoError}</p></div>{/if}
      {#each autoSettings as s2 (s2.key)}
        <div class="sauto auto-row">
          <div class="srow">
            <div class="grow"><b class="auto-label">{s2.label}</b><div class="faint">{s2.description}</div><div class="faint auto-status" role="status">{autoCapNote(s2)}</div></div>
            <input type="checkbox" aria-label={s2.label} bind:checked={s2.enabled} disabled={autoBusy === s2.key} onchange={() => void saveAutoSetting(s2.key)} />
          </div>
          <div class="sform fields">
            <label class="field"><span>Owner agent</span><input bind:value={s2.owner} maxlength="128" placeholder="agent name" onchange={() => void saveAutoSetting(s2.key)} /></label>
            <label class="field"><span>Cooldown (minutes)</span><input type="number" min="0" max="10080" bind:value={s2.cooldown_mins} onchange={() => void saveAutoSetting(s2.key)} /></label>
            <label class="field"><span>Max runs per day</span><input type="number" min="0" max="100000" bind:value={s2.max_runs_per_day} onchange={() => void saveAutoSetting(s2.key)} /></label>
          </div>
        </div>
      {/each}
    </section>
    {#if autoRuns.length}
      <section class="sbox">
        <header><h3>Recent runs</h3></header>
        {#each autoRuns.slice(0, 8) as r (r.id)}
          <div class="srow"><code>{r.trigger_key} {r.status}</code><span class="grow faint">{r.detail ?? ""}</span><span class="faint">{ago(r.created_at)}</span></div>
        {/each}
      </section>
    {/if}
    <p class="faint">Every trigger is off by default. Each run counts against its cooldown and daily cap; a cap of 0 means no daily limit.</p>
    {/if}
        </div>
      </div>
    </div>

    {#if shareProject}
      <div class="scrim" onclick={(e) => e.target === e.currentTarget && closeShare()} role="presentation">
      <div class="dialog share-modal" role="dialog" aria-modal="true" aria-labelledby="share-title">
        <div class="row share-head">
          <h2 id="share-title">Share {shareProject.key}</h2>
          <span class="tag">{shareProject.visibility}</span>
          <span class="grow"></span>
          <button class="ghost close" aria-label="Close" onclick={closeShare}><Icon name="x" size={16} /></button>
        </div>
        <p class="faint">{shareProject.name} {shareProject.forgejo_repo ? `- ${shareProject.forgejo_repo}` : ""}</p>

        <div class="share-list">
          {#each shares as member (member.user_id)}
            <div class="row share-row">
              <Avatar name={member.login} />
              <div class="grow share-who">
                <b>{member.display_name}</b>
                <span>@{member.login}</span>
              </div>
              {#if member.role === "owner"}
                <span class="faint">Owner</span>
              {:else}
                <select

                  value={member.role}
                  disabled={shareBusy}
                  aria-label={`Role for ${member.login}`}
                  onchange={(e) => changeShareRole(member, e.currentTarget.value as "editor" | "viewer")}
                >
                  <option value="editor">Editor</option>
                  <option value="viewer">Viewer</option>
                </select>
                <button class="ghost remove" disabled={shareBusy} aria-label={`Remove ${member.login}`} onclick={() => removeShare(member)}><Icon name="x" /></button>
              {/if}
            </div>
          {:else}
            <p class="faint">Only the owner has access right now.</p>
          {/each}
        </div>

        {#if ownsShared}
          <div class="share-add invite-new">
            <h3>Invite with a link</h3>
            {#if inviteError}<p class="err" role="alert">{inviteError}</p>{/if}
            {#if inviteUrl}
              <div class="row">
                <input id="invite-url" readonly value={inviteUrl} aria-label="Invite link" onfocus={(e) => e.currentTarget.select()} />
                <button class="primary" onclick={() => copyInvite(document.getElementById("invite-url") as HTMLInputElement | null)}>{inviteCopied ? "Copied" : "Copy link"}</button>
              </div>
              <p class="faint">Send this to one person. It works once, lasts 7 days, and is only shown now.</p>
            {:else}
              <div class="row">
                <select bind:value={inviteRole} aria-label="Role for the invite">
                  <option value="editor">Editor</option>
                  <option value="viewer">Viewer</option>
                </select>
                <button class="primary" disabled={shareBusy} onclick={createInvite}>Create link</button>
              </div>
              <p class="faint">They sign in with GitHub and land in the project. They don't need an account first.</p>
            {/if}
            {#each invites as invite (invite.id)}
              <div class="row invite-row">
                <span class="grow">{invite.role === "editor" ? "Editor" : "Viewer"} link, until {inviteEnds(invite.expires_at)}</span>
                <button class="ghost" disabled={shareBusy} onclick={() => cancelInvite(invite)}>Cancel link</button>
              </div>
            {/each}
          </div>
        {/if}

        <div class="share-add">
          <h3>Add someone who has signed in before</h3>
          <div class="row">
            <input placeholder="@login or display name" bind:value={shareLogin} />
            <select bind:value={shareRole} aria-label="Role for new person">
              <option value="editor">Editor</option>
              <option value="viewer">Viewer</option>
            </select>
            <button class="primary" disabled={shareBusy || !shareLogin.trim()} onclick={addShare}>Add</button>
          </div>
          <p class="faint">
            Viewers can read and comment; editors can create, edit and move issues.
          </p>
          {#if shareError}<p class="err">{shareError}</p>{/if}
        </div>
      </div>
      </div>
    {/if}
  {/if}
</div>

<style>
  .wrap { height: 100%; min-height: 0; }
  .err { margin: 0; color: var(--danger); font-size: 12px; }
  .share-add h3 { margin: 0 0 8px; font-size: 13px; font-weight: 600; }
  .invite-new { margin-bottom: 18px; }
  .share-add input { flex: 1; min-width: 0; }
  .share-add p { margin-top: 8px; }
  .invite-row { margin-top: 8px; font-size: 13px; }
  .toggles { gap: 5px; }
  .import-area { width: 100%; }
  textarea { width: 100%; }
</style>
