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
  } from "@breadboard/api-client";
  import { ago, api, errMsg, store } from "./store.svelte";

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
  function epicIssueCounts(id: number) {
    const list = store.issues.filter((i) => i.epic_id === id && i.type !== "pr");
    const done = list.filter((i) => i.status === "done").length;
    return { done, total: list.length };
  }

  // share dialog
  let shareProject = $state<Project | null>(null);
  let shares = $state<ProjectShare[]>([]);
  let shareLogin = $state("");
  let shareRole = $state<"editor" | "viewer">("editor");
  let shareBusy = $state(false);
  let shareError = $state<string | null>(null);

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
    try {
      shares = await api.listShares(p.id);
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
  }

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

  function initials(name: string) {
    return name.trim().slice(0, 2).toUpperCase() || "?";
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

<div class="wrap">
  {#if loading}
    <p class="dim">loading…</p>
  {:else}
    <div class="settings">
      <nav class="stabs" aria-label="Settings sections">
        {#each STABS as st (st[0])}
          <button class:on={stab === st[0]} aria-current={stab === st[0] ? "page" : undefined} onclick={() => (stab = st[0])}>{st[1]}</button>
        {/each}
      </nav>
      <div class="spane">
        <div class="scol">
          <div class="shead"><h2>{stabMeta[1]}</h2><p class="faint">{stabMeta[2]}</p></div>
    {#if stab === "connections"}
    <section class="card sbox">
      <h2>Connections</h2>
      <div class="conn-row">
        <div class="conn-name">
          <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path fill="currentColor" d="M12 .5C5.65.5.5 5.65.5 12c0 5.08 3.29 9.39 7.86 10.91.58.11.79-.25.79-.56 0-.28-.01-1.02-.02-2-3.2.7-3.88-1.54-3.88-1.54-.52-1.33-1.28-1.68-1.28-1.68-1.05-.72.08-.7.08-.7 1.16.08 1.77 1.19 1.77 1.19 1.03 1.77 2.7 1.26 3.36.96.1-.75.4-1.26.73-1.55-2.55-.29-5.24-1.28-5.24-5.69 0-1.26.45-2.29 1.19-3.1-.12-.29-.52-1.46.11-3.05 0 0 .97-.31 3.18 1.18a11.1 11.1 0 0 1 5.8 0c2.2-1.49 3.17-1.18 3.17-1.18.63 1.59.23 2.76.11 3.05.74.81 1.19 1.84 1.19 3.1 0 4.42-2.69 5.39-5.25 5.68.41.36.78 1.06.78 2.14 0 1.55-.01 2.8-.01 3.18 0 .31.21.68.8.56A11.5 11.5 0 0 0 23.5 12C23.5 5.65 18.35.5 12 .5z"/></svg>
          <b>GitHub</b>
          {#if connections?.github.connected}
            <span class="badge on">connected</span>
          {:else if connections?.github_configured}
            <span class="badge">not connected</span>
          {:else}
            <span class="badge">not configured</span>
          {/if}
        </div>
        <span class="dim conn-who">
          {#if connections?.github.connected}
            @{connections.github.login}
          {:else}
            Sign in with GitHub to sync your own repos.
          {/if}
        </span>
        <div class="conn-actions">
          {#if connections?.github.connected}
            <a class="btn" href="/auth/github/install?next=/settings">
              {connections.github_installations.length ? "Add installation" : "Install app"}
            </a>
            <button disabled={busy} onclick={disconnectGitHub}>Disconnect</button>
          {:else if connections?.github_configured}
            <a class="btn primary" href="/auth/github/login?next=/settings">Connect GitHub</a>
          {/if}
        </div>
      </div>
      {#if connections?.github.connected}
        <p class="hint">
          {#if connections.github_installations.length}
            App installed for {connections.github_installations.map((i) => i.account_login).join(", ")}.
            {ghRepos.length} repositories available.
          {:else}
            The app is not installed yet. Install it to choose which repositories breadboard can read.
          {/if}
          <a href="https://github.com/settings/installations" target="_blank" rel="noreferrer">Manage on GitHub</a>
        </p>
      {/if}

      <div class="conn-row">
        <div class="conn-name">
          <svg viewBox="0 0 16 16" width="18" height="18" aria-hidden="true"><path d="M5 3.5a1.8 1.8 0 1 0 0 3.6 1.8 1.8 0 0 0 0-3.6zm6 0a1.8 1.8 0 1 0 0 3.6 1.8 1.8 0 0 0 0-3.6zM5 9a1.8 1.8 0 1 0 0 3.6A1.8 1.8 0 0 0 5 9zm0 0v-.4c0-1 .8-1.8 1.8-1.8h2.4c1 0 1.8.8 1.8 1.8v.4" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
          <b>git.breadway.dev</b>
          {#if connections?.forgejo.connected}
            <span class="badge on">connected</span>
          {:else}
            <span class="badge">not connected</span>
          {/if}
        </div>
        <span class="dim conn-who">
          {#if connections?.forgejo.connected}@{connections.forgejo.login}{:else}Forgejo issues still sync through the service token.{/if}
        </span>
        <div class="conn-actions">
          {#if connections?.forgejo_configured}
            <a class="btn" href="/auth/login?next=/settings">Reconnect</a>
          {/if}
        </div>
      </div>
    </section>

    {#if pickerRows.length && !pickerDismissed}
      <section class="card">
        <h2>
          Choose GitHub repositories
          <span class="count">{pickerRows.length} available</span>
          <button class="ghost" onclick={() => (pickerDismissed = true)}>Not now</button>
        </h2>
        <p class="hint" style="margin-top:0">
          The GitHub App can see these repositories. Pick the ones to sync; each gets its own
          private project and a key derived from the repo name.
        </p>
        <label class="pick-all">
          <input type="checkbox" checked={allPicked} onchange={toggleAllRepos} />
          Select all
        </label>
        <div class="picker-list">
          {#each pickerRows as r (r.full_name)}
            <label class="repo-choice">
              <input
                type="checkbox"
                checked={selectedRepos.includes(r.full_name)}
                onchange={() => toggleRepo(r.full_name)}
              />
              <span class="mono">{r.full_name}</span>
              {#if r.private}<span class="badge">private</span>{/if}
              <span class="key-preview">{r.key}</span>
            </label>
          {/each}
        </div>
        <div class="add-row" style="margin-top:12px">
          <button
            class="primary"
            disabled={connectBusy || !selectedRepos.length}
            onclick={connectSelected}
          >
            Connect {selectedRepos.length || ""} selected
          </button>
          <span class="hint" style="margin:0">You can connect more repos here later.</span>
        </div>
        {#if connectErrors.length}
          {#each connectErrors as error}<p class="err">{error}</p>{/each}
        {/if}
      </section>
    {/if}

    {/if}
    {#if stab === "projects"}
    <section class="card sbox">
      <h2>
        Projects
        <span class="count">{filteredProjects.length}/{store.projects.length}</span>
        <input
          class="search"
          type="search"
          placeholder="Filter…"
          bind:value={projectFilter}
        />
      </h2>
      <table>
        <thead>
          <tr><th>Key</th><th>Name</th><th>Repo</th><th>Visibility</th><th>People</th><th></th></tr>
        </thead>
        <tbody>
          {#each filteredProjects as p (p.id)}
            <tr>
              <td class="mono">{p.key}</td>
              <td>
                <input
                  value={p.name}
                  onblur={(e) => e.currentTarget.value.trim() && e.currentTarget.value !== p.name && rename(p.id, e.currentTarget.value.trim())}
                />
              </td>
              <td>
                <div class="repo-cell">
                  <input
                    class="repo-input"
                    value={p.forgejo_repo ?? ""}
                    placeholder="owner/name"
                    onblur={(e) => e.currentTarget.value.trim() !== (p.forgejo_repo ?? "") && setProjectRepo(p.id, e.currentTarget.value, p.provider)}
                  />
                  <select
                    class="mini"
                    value={p.provider}
                    aria-label="Repo host"
                    onchange={(e) => setProjectRepo(p.id, p.forgejo_repo ?? "", e.currentTarget.value as GitProvider)}
                  >
                    <option value="forgejo">Forgejo</option>
                    <option value="github">GitHub</option>
                  </select>
                </div>
              </td>
              <td>
                <select
                  class="mini"
                  value={p.visibility}
                  aria-label="Project visibility"
                  onchange={(e) => setVisibility(p.id, e.currentTarget.value as "public" | "private")}
                >
                  <option value="private">Private</option>
                  <option value="public">Public</option>
                </select>
              </td>
              <td class="dim">
                {#if p.owner_id === store.me?.id}
                  <span class="badge">you</span>
                {/if}
                {#if p.member_count > 0}
                  <span class="badge private">{p.member_count} shared</span>
                {/if}
              </td>
              <td class="right">
                <button disabled={busy} onclick={() => openShare(p)}>Share</button>
                <button disabled={busy} onclick={() => toggleArchive(p.id, !p.archived)}>
                  {p.archived ? "Unarchive" : "Archive"}
                </button>
              </td>
            </tr>
          {:else}
            <tr><td colspan="6" class="dim">No projects match "{projectFilter}".</td></tr>
          {/each}
        </tbody>
      </table>
      <div class="add-form">
        <span class="add-label">Add project</span>
        <div class="add-row">
          <input placeholder="KEY" bind:value={npKey} maxlength="8" style="width:80px" />
          <input placeholder="Name" bind:value={npName} />
          <input placeholder="owner/name (optional)" bind:value={npRepo} style="width:200px" />
          <select bind:value={npProvider} aria-label="Repo host">
            <option value="forgejo">Forgejo</option>
            <option value="github">GitHub</option>
          </select>
          <select bind:value={npVisibility} aria-label="Project visibility">
            <option value="private">Private</option>
            <option value="public">Public</option>
          </select>
          <button class="primary" disabled={busy || !npKey.trim() || !npName.trim()} onclick={createProject}>
            Add project
          </button>
        </div>
        <p class="hint">
          New projects are private by default. Repo-less projects are for planning / roadmap items.
          Write <code>github:owner/name</code> or <code>forgejo:owner/name</code> to set the host in the field.
          Use "Add &amp; sync a repo" below to import issues and keep them in sync.
        </p>
      </div>
    </section>

    {/if}
    {#if stab === "repos"}
    <section class="card sbox">
      <h2>
        Synced repos
        <span class="count">{filteredRepos.length}/{store.repos.length}</span>
        <input
          class="search"
          type="search"
          placeholder="Filter…"
          bind:value={repoFilter}
        />
        <button class="ghost" disabled={busy} onclick={syncNow}>Sync now</button>
      </h2>
      <table>
        <thead>
          <tr><th>Repo</th><th>Provider</th><th>Project</th><th>Status</th><th>Last synced</th><th></th></tr>
        </thead>
        <tbody>
          {#each filteredRepos as r (r.provider + ":" + r.repo)}
            <tr>
              <td class="mono">{r.repo}</td>
              <td><span class="badge">{providerLabel(r.provider)}</span></td>
              <td class="mono">{r.project_key ?? "-"}</td>
              <td><span class="badge" class:on={r.enabled} class:off={!r.enabled}>{r.enabled ? "enabled" : "disabled"}</span></td>
              <td class="dim">{r.last_synced_at ? new Date(r.last_synced_at).toLocaleString() : "never"}</td>
              <td class="right">
                {#if r.enabled}
                  <button disabled={busy} onclick={() => removeRepo(r.repo, r.provider)}>Disable</button>
                {/if}
              </td>
            </tr>
          {:else}
            <tr><td colspan="6" class="dim">{store.repos.length ? `No repos match "${repoFilter}".` : "No repos synced yet."}</td></tr>
          {/each}
        </tbody>
      </table>
      <div class="add-form">
        <span class="add-label">Add &amp; sync a repo</span>
        <div class="add-row">
          <select bind:value={arProvider} aria-label="Repo host">
            <option value="forgejo">Forgejo</option>
            <option value="github">GitHub</option>
          </select>
          <input
            placeholder="owner/name or github:owner/name"
            bind:value={arRepo}
            list={arProvider === "github" ? "github-repos" : undefined}
            style="width:200px"
          />
          <datalist id="github-repos">
            {#each githubRepos as repo (repo)}<option value={repo}></option>{/each}
          </datalist>
          <input placeholder="KEY" bind:value={arKey} maxlength="8" style="width:80px" />
          <input placeholder="display name (optional)" bind:value={arName} />
          <button class="primary" disabled={busy || !arRepo.includes('/') || !arKey.trim()} onclick={addRepo}>
            Add &amp; sync
          </button>
        </div>
        <p class="hint">
          Write <code>github:owner/name</code> or <code>forgejo:owner/name</code> to override the host.
          GitHub private repos are read with the App installation token, never your personal token.
          {#if arProvider === "github" && !connections?.github.connected}
            Connect GitHub above first.
          {/if}
          Forgejo real-time updates use a webhook at <code>{store.serverBase}/webhooks/forgejo</code>;
          GitHub uses the App webhook at <code>{store.serverBase}/webhooks/github</code>.
        </p>
      </div>
    </section>

    {/if}
    {#if stab === "cycles"}
    <section class="card sbox">
      <h2>Cycles &amp; releases</h2>
      <table>
        <thead>
          <tr><th>Name</th><th>Dates</th><th>Default projects</th><th>Issues</th><th>Status</th><th></th></tr>
        </thead>
        <tbody>
          {#each store.cycles as c (c.id)}
            {@const counts = cycleCounts(c.id)}
            <tr>
              <td>{c.name}</td>
              <td class="dim mono">{c.starts_on} → {c.ends_on}</td>
              <td><select multiple size="3" disabled={busy} bind:value={c.project_ids} onchange={(e) => updateCycleProjects(c.id, Array.from(e.currentTarget.selectedOptions, (o) => Number(o.value)))}>
                {#each store.projects as p (p.id)}<option value={p.id}>{p.key}</option>{/each}
              </select></td>
              <td class="dim">{counts.done}/{counts.total} done</td>
              <td><span class="badge" class:on={!c.closed} class:off={c.closed}>{c.closed ? "closed" : "open"}</span></td>
              <td class="right">
                <button disabled={busy} onclick={() => toggleCycle(c.id, c.closed)}>
                  {c.closed ? "Reopen" : "Close & archive"}
                </button>
              </td>
            </tr>
          {:else}
            <tr><td colspan="6" class="dim">No cycles yet.</td></tr>
          {/each}
        </tbody>
      </table>
      <div class="add-form">
        <span class="add-label">New cycle</span>
        <div class="add-row">
          <input placeholder="Name (e.g. BOS 0.6.2)" bind:value={ncName} style="width:200px" />
          <input type="date" bind:value={ncStart} />
          <input type="date" bind:value={ncEnd} />
          <select multiple size="3" bind:value={ncProjects} aria-label="Projects for new issue defaults">
            {#each store.projects as p (p.id)}<option value={p.id}>{p.key}</option>{/each}
          </select>
          <button
            class="primary"
            disabled={busy || !ncName.trim() || !ncStart || !ncEnd}
            onclick={createCycle}
          >
            Add cycle
          </button>
        </div>
        <p class="hint">
          New issues in selected projects default to this cycle. Existing issues are never moved.
          If multiple open cycles select a project, new issues must specify a cycle explicitly.
          Closing one archives its done issues off the default board/backlog view.
        </p>
      </div>
    </section>

    {/if}
    {#if stab === "epics"}
    <section class="card sbox">
      <h2>Epics <span class="count">{epicsShown.length}</span></h2>
      {#each epicsShown as e (e.id)}
        {@const cnt = epicIssueCounts(e.id)}
        <div class="epic-row">
          <span class="badge mono">{e.key}</span>
          <div class="epic-main">
            <input class="epic-title" aria-label="Epic title" value={e.title} onchange={(ev) => { const t = ev.currentTarget.value.trim(); if (t && t !== e.title) void epicRun(() => api.updateEpic(e.id, { title: t })); }} />
            {#if e.description}<span class="faint">{e.description}</span>{/if}
          </div>
          <span class="faint">{cnt.done}/{cnt.total} done</span>
          <button class="btn sm ghost" disabled={epicBusy} onclick={() => { store.setOnlyFilter("epics", e.id); store.view = "board"; }}>Show on board</button>
          <button class="btn sm ghost" disabled={epicBusy} onclick={() => void epicRun(() => api.updateEpic(e.id, { archived: !e.archived }))}>{e.archived ? "Unarchive" : "Archive"}</button>
          {#if confirmEpic === e.id}
            <span class="faint">Delete {e.key}? Its issues stay, unlinked.</span>
            <button class="btn sm ghost" onclick={() => (confirmEpic = null)}>Cancel</button>
            <button class="btn sm danger" onclick={() => { confirmEpic = null; void epicRun(() => api.deleteEpic(e.id)); }}>Delete</button>
          {:else}
            <button class="btn sm ghost danger" onclick={() => (confirmEpic = e.id)}>Delete</button>
          {/if}
        </div>
      {:else}
        <p class="hint">No epics yet. Add one below, then set it from an issue.</p>
      {/each}
      {#if archivedEpics}
        <button class="btn sm ghost" onclick={() => (showArchivedEpics = !showArchivedEpics)}>{showArchivedEpics ? "Hide" : "Show"} {archivedEpics} archived</button>
      {/if}
    </section>
    <section class="card sbox">
      <h2>New epic</h2>
      <div class="add-row">
        <input placeholder="KEY" bind:value={epicKey} maxlength="12" aria-label="New epic key" />
        <input placeholder="Epic title" bind:value={epicTitle} aria-label="New epic title" onkeydown={(ev) => ev.key === "Enter" && epicKey.trim() && epicTitle.trim() && createEpic()} />
        <button class="primary" disabled={epicBusy || !epicKey.trim() || !epicTitle.trim()} onclick={createEpic}>New epic</button>
      </div>
    </section>
    {/if}
    {#if stab === "import"}
    <section class="card sbox">
      <h2>Import markdown outline</h2>
      <label><input type="checkbox" bind:checked={imRepair} /> Repair existing unlinked cards (dry-run first)</label>
      <p class="hint">
        Paste an outline; "##" headings become epics and "- [ ]" / "- [x]" items become issues,
        filed under the project you pick.
      </p>
      <div class="add-row">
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
      <div class="add-row">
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
        <p class="hint">
          {imResult.epics_created.length} epic(s), {imResult.issues_created.length} issue(s)
          {imResult.skipped.length ? `, ${imResult.skipped.length} skipped` : ""}
        </p>
        {#if imResult.epics_created.length}<p class="hint">Epics: {imResult.epics_created.join(", ")}</p>{/if}
        {#if imResult.issues_created.length}<p class="hint">Issues: {imResult.issues_created.join(", ")}</p>{/if}
        {#if imResult.skipped.length}<p class="hint">Skipped: {imResult.skipped.join(", ")}</p>{/if}
        {#if imResult.remote_would_create.length}<p class="hint">Would create remotely: {imResult.remote_would_create.join(", ")}</p>{/if}
        {#each imResult.pending_writebacks as pending}<p class="error">Writeback pending for {pending.key}: {pending.error}</p>{/each}
      {/if}
    </section>

    {/if}
    {#if stab === "notifications" && prefs}
      <section class="card sbox">
        <h2>Notifications</h2>
        <label class="toggle">
          <input type="checkbox" bind:checked={prefs.assigned} onchange={savePrefs} />
          <span class="track"><span class="thumb"></span></span>
          <span>When an issue is assigned to me</span>
        </label>
        <label class="toggle">
          <input type="checkbox" bind:checked={prefs.mention} onchange={savePrefs} />
          <span class="track"><span class="thumb"></span></span>
          <span>When I'm @mentioned in a comment or description</span>
        </label>
        <label class="toggle">
          <input type="checkbox" bind:checked={prefs.cycle} onchange={savePrefs} />
          <span class="track"><span class="thumb"></span></span>
          <span>When a cycle I have issues in starts or ends</span>
        </label>
        <label class="toggle">
          <input type="checkbox" bind:checked={prefs.approvals} onchange={savePrefs} />
          <span class="track"><span class="thumb"></span></span>
          <span>Gotify pings for urgent and incident approval asks</span>
        </label>
        <p class="hint">
          Desktop pop-ups use your browser's notification permission. For pop-ups on the bread
          desktop, run <code>modules/breadboard.lua</code> in breadd.
        </p>
      </section>
    {/if}

    {#if stab === "automation"}
    <section class="card sbox">
      <h2>Automation</h2>
      <p class="hint">
        Every trigger is <b>off by default</b>: nothing runs and no quota is spent until you
        enable one here. When on, each run is accounted against its cooldown and daily cap;
        reaching the cap stops the trigger and records the refusal below instead of retrying.
        A cap of 0 means no daily limit (the cooldown still applies).
      </p>
      {#if autoError}
        <p class="auto-error" role="alert">{autoError}</p>
      {/if}
      {#each autoSettings as s2 (s2.key)}
        <div class="auto-row">
          <div class="auto-main">
            <label class="toggle">
              <input
                type="checkbox"
                bind:checked={s2.enabled}
                disabled={autoBusy === s2.key}
                onchange={() => void saveAutoSetting(s2.key)}
              />
              <span class="track"><span class="thumb"></span></span>
              <span class="auto-label">{s2.label}</span>
            </label>
            <p class="hint auto-desc">{s2.description}</p>
            <p class="auto-status" role="status">{autoCapNote(s2)}</p>
          </div>
          <div class="auto-fields">
            <label>
              Owner agent
              <input
                class="auto-input"
                bind:value={s2.owner}
                maxlength="128"
                placeholder="agent name"
                onchange={() => void saveAutoSetting(s2.key)}
              />
            </label>
            <label>
              Cooldown (minutes)
              <input
                class="auto-input num"
                type="number"
                min="0"
                max="10080"
                bind:value={s2.cooldown_mins}
                onchange={() => void saveAutoSetting(s2.key)}
              />
            </label>
            <label>
              Max runs/day
              <input
                class="auto-input num"
                type="number"
                min="0"
                max="100000"
                bind:value={s2.max_runs_per_day}
                onchange={() => void saveAutoSetting(s2.key)}
              />
            </label>
          </div>
        </div>
      {/each}
      {#if autoRuns.length}
        <h3 class="auto-runs-head">Recent runs</h3>
        <ul class="auto-runs">
          {#each autoRuns.slice(0, 8) as r (r.id)}
            <li>
              <code>{r.trigger_key}</code> {r.status}
              {#if r.detail}<span class="auto-run-detail">{r.detail}</span>{/if}
              <span class="auto-run-when">{ago(r.created_at)}</span>
            </li>
          {/each}
        </ul>
      {/if}
    </section>
    {/if}
        </div>
      </div>
    </div>

    {#if shareProject}
      <div class="share-scrim" onclick={closeShare} role="presentation"></div>
      <div class="share-modal" role="dialog" aria-modal="true" aria-labelledby="share-title">
        <div class="share-head">
          <h3 id="share-title">Share {shareProject.key}</h3>
          <span class="badge private">{shareProject.visibility}</span>
          <button class="close" aria-label="Close" onclick={closeShare}>x</button>
        </div>
        <p class="hint share-sub">{shareProject.name} {shareProject.forgejo_repo ? `- ${shareProject.forgejo_repo}` : ""}</p>

        <div class="share-list">
          {#each shares as member (member.user_id)}
            <div class="share-row">
              {#if member.avatar_url}
                <img class="share-avatar" src={member.avatar_url} alt="" width="26" height="26" />
              {:else}
                <span class="share-avatar initial">{initials(member.display_name)}</span>
              {/if}
              <div class="share-who">
                <b>{member.display_name}</b>
                <span>@{member.login}</span>
              </div>
              {#if member.role === "owner"}
                <span class="badge">Owner</span>
              {:else}
                <select
                  class="mini"
                  value={member.role}
                  disabled={shareBusy}
                  aria-label={`Role for ${member.login}`}
                  onchange={(e) => changeShareRole(member, e.currentTarget.value as "editor" | "viewer")}
                >
                  <option value="editor">Editor</option>
                  <option value="viewer">Viewer</option>
                </select>
                <button class="remove" disabled={shareBusy} aria-label={`Remove ${member.login}`} onclick={() => removeShare(member)}>x</button>
              {/if}
            </div>
          {:else}
            <p class="hint">Only the owner has access right now.</p>
          {/each}
        </div>

        <div class="share-add">
          <div class="add-row">
            <input placeholder="@login or display name" bind:value={shareLogin} />
            <select bind:value={shareRole} aria-label="Role for new person">
              <option value="editor">Editor</option>
              <option value="viewer">Viewer</option>
            </select>
            <button disabled={shareBusy || !shareLogin.trim()} onclick={addShare}>Add</button>
          </div>
          <p class="hint">
            They need a breadboard account first. GitHub users can sign in from the login screen.
            Viewers can read and comment; editors can create, edit and move issues.
          </p>
          {#if shareError}<p class="err">{shareError}</p>{/if}
        </div>
      </div>
    {/if}
  {/if}
</div>

<style>
  .wrap {
    height: 100%;
    overflow-y: auto;
    padding: 20px 24px 40px;
  }
  .wrap > * {
    max-width: 920px;
    margin-left: auto;
    margin-right: auto;
  }
  .card {
    background: var(--surface);
    border: 1px solid var(--line);
    border-radius: 12px;
    padding: 16px 18px;
    margin-bottom: 18px;
  }
  h2 {
    margin: 0 0 4px;
    font: 700 16px/1.2 var(--font-display);
    letter-spacing: -0.01em;
    color: var(--ink);
    border-bottom: 1px solid var(--line);
    padding-bottom: 10px;
    margin-bottom: 8px;
    display: flex;
    align-items: center;
    gap: 10px;
  }
  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
    margin: 4px 0;
  }
  th {
    text-align: left;
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--ink-dim);
    padding: 6px 8px;
  }
  td {
    padding: 8px;
    border-top: 1px solid var(--bg);
  }
  tbody tr:hover td {
    background: color-mix(in srgb, var(--bg) 50%, transparent);
  }
  .mono {
    font-family: var(--font-mono);
    font-size: 12px;
  }
  .repo-input {
    width: 100%;
    box-sizing: border-box;
    font-family: var(--font-mono);
    font-size: 12px;
  }
  .dim {
    color: var(--ink-dim);
  }
  .right {
    text-align: right;
    white-space: nowrap;
  }
  .badge {
    display: inline-block;
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    padding: 1px 7px;
    border-radius: 999px;
    border: 1px solid var(--border);
    color: var(--ink-dim);
    margin-right: 8px;
  }
  .badge.on {
    color: var(--status-done);
    border-color: var(--status-done);
  }
  .badge.off {
    color: var(--ink-dim);
    border-color: var(--border);
  }
  input,
  select,
  textarea {
    background: var(--bg);
    border: 1px solid var(--line-2);
    border-radius: 7px;
    padding: 6px 9px;
    color: var(--ink);
    font: inherit;
    font-size: 13px;
    outline: none;
  }
  input:focus,
  select:focus,
  textarea:focus {
    border-color: color-mix(in srgb, var(--accent) 60%, transparent);
  }
  input::placeholder,
  textarea::placeholder {
    color: var(--ink-3);
  }
  .add-form {
    margin-top: 14px;
    padding: 12px 14px;
    background: var(--bg);
    border: 1px dashed var(--line-2);
    border-radius: 10px;
  }
  .add-label {
    display: block;
    font-size: 11px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--ink-dim);
    margin-bottom: 8px;
  }
  .add-row {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    align-items: center;
  }
  button {
    background: var(--raise);
    border: 1px solid var(--line-2);
    border-radius: 7px;
    padding: 6px 12px;
    color: var(--ink);
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }
  button:hover:not(:disabled) {
    border-color: var(--accent);
  }
  button:disabled {
    opacity: 0.5;
    cursor: default;
  }
  button.ghost {
    margin-left: auto;
  }
  .count {
    font-weight: 400;
    text-transform: none;
    letter-spacing: normal;
    font-variant-numeric: tabular-nums;
    color: var(--ink-dim);
  }
  .search {
    margin-left: auto;
    width: 160px;
    font-size: 12px;
    text-transform: none;
    letter-spacing: normal;
  }
  button.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--on-accent);
    font-weight: 600;
  }
  button.primary:hover:not(:disabled) {
    filter: brightness(1.08);
  }
  button.primary:disabled {
    background: var(--surface);
    border-color: var(--border);
    color: var(--ink-dim);
  }
  .hint {
    font-size: 12px;
    color: var(--ink-dim);
    margin-top: 8px;
  }
  /* BB-164 automation trigger rows. */
  .auto-row {
    display: flex;
    flex-wrap: wrap;
    gap: 10px 18px;
    align-items: flex-start;
    justify-content: space-between;
    padding: 12px 0;
    border-top: 1px solid var(--line);
  }
  .auto-main {
    flex: 1 1 300px;
    min-width: 0;
  }
  .auto-label {
    font-weight: 600;
  }
  .auto-desc {
    margin-top: 6px;
  }
  .auto-status {
    margin: 6px 0 0;
    font-size: 11.5px;
    color: var(--ink-dim);
    font-family: var(--font-mono);
  }
  .auto-fields {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: flex-end;
  }
  .auto-fields label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 11px;
    font-weight: 600;
    color: var(--ink-dim);
  }
  .auto-input {
    padding: 6px 8px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--bg);
    color: var(--ink);
    font-size: 12px;
  }
  .auto-input.num {
    width: 96px;
  }
  .auto-input:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .auto-error {
    margin: 8px 0 0;
    font-size: 12px;
    color: #e05252;
  }
  .auto-runs-head {
    margin: 14px 0 6px;
    font-size: 12px;
  }
  .auto-runs {
    margin: 0;
    padding: 0;
    list-style: none;
    font-size: 12px;
    color: var(--ink-dim);
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .auto-run-detail {
    overflow-wrap: anywhere;
  }
  .auto-run-when {
    color: var(--ink-3);
    font-family: var(--font-mono);
    font-size: 11px;
  }
  .err {
    font-size: 12px;
    color: #e05252;
    margin-top: 8px;
  }
  .import-area {
    width: 100%;
    box-sizing: border-box;
    font-family: var(--font-mono);
    font-size: 12px;
    resize: vertical;
    margin-top: 10px;
  }
  .conn-row {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 0;
    border-top: 1px solid var(--line);
  }
  .conn-row:first-of-type {
    border-top: 0;
    padding-top: 0;
  }
  .conn-name {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 210px;
  }
  .conn-who {
    flex: 1;
    min-width: 0;
    font-size: 12px;
  }
  .conn-actions {
    display: flex;
    gap: 6px;
  }
  .conn-actions .btn {
    text-decoration: none;
  }
  .pick-all {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 12px;
    color: var(--ink-dim);
    margin: 10px 0 4px;
  }
  .picker-list {
    border: 1px solid var(--line);
    border-radius: 9px;
    overflow: hidden;
  }
  .repo-choice {
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 8px 12px;
    border-top: 1px solid var(--line);
    cursor: pointer;
  }
  .repo-choice:first-child {
    border-top: 0;
  }
  .repo-choice:hover {
    background: color-mix(in srgb, var(--bg) 55%, transparent);
  }
  .key-preview {
    margin-left: auto;
    font: 500 10px/1 var(--font-mono);
    letter-spacing: 0.04em;
    color: var(--accent);
    background: var(--accent-soft);
    border: 1px solid color-mix(in srgb, var(--accent) 30%, transparent);
    border-radius: 4px;
    padding: 3px 6px;
  }
  .repo-cell {
    display: flex;
    gap: 5px;
    align-items: center;
  }
  .mini {
    padding: 4px 6px;
    font-size: 11px;
    border-radius: 6px;
  }
  .share-scrim {
    position: fixed;
    inset: 0;
    background: rgba(8, 7, 6, 0.66);
    z-index: 40;
  }
  .share-modal {
    position: fixed;
    z-index: 41;
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
    width: 520px;
    max-width: calc(100% - 40px);
    background: var(--surface);
    border: 1px solid var(--line-2);
    border-radius: 14px;
    box-shadow: var(--shadow-pop);
    padding: 18px 20px;
  }
  .share-head {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .share-head h3 {
    margin: 0;
    font: 700 17px/1.2 var(--font-display);
  }
  .share-head .close {
    margin-left: auto;
    background: transparent;
    border: 0;
    color: var(--ink-dim);
    font-size: 14px;
  }
  .share-sub {
    margin-top: 4px;
  }
  .share-list {
    border: 1px solid var(--line);
    border-radius: 9px;
    margin-top: 14px;
    overflow: hidden;
  }
  .share-list .hint {
    margin: 0;
    padding: 12px;
  }
  .share-row {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 9px 12px;
    border-top: 1px solid var(--line);
  }
  .share-row:first-child {
    border-top: 0;
  }
  .share-avatar {
    width: 26px;
    height: 26px;
    border-radius: 50%;
    object-fit: cover;
    flex-shrink: 0;
  }
  .share-avatar.initial {
    display: grid;
    place-items: center;
    background: var(--accent);
    color: var(--on-accent);
    font: 700 10px/1 var(--font-ui);
  }
  .share-who {
    min-width: 0;
    flex: 1;
  }
  .share-who b {
    display: block;
    font-size: 12.5px;
  }
  .share-who span {
    display: block;
    font-size: 11px;
    color: var(--ink-3);
  }
  .share-row .remove {
    background: transparent;
    border: 0;
    color: var(--ink-3);
    padding: 4px 6px;
    font-size: 13px;
  }
  .share-row .remove:hover {
    color: var(--danger);
  }
  .share-add {
    margin-top: 14px;
    padding: 12px;
    border: 1px dashed var(--line-2);
    border-radius: 9px;
    background: var(--bg);
  }
  code {
    background: var(--surface);
    padding: 1px 4px;
    border-radius: 3px;
  }
  .toggle {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: 13px;
    padding: 8px 0;
    cursor: pointer;
  }
  .toggle input {
    position: absolute;
    opacity: 0;
    width: 0;
    height: 0;
  }
  .toggle .track {
    position: relative;
    width: 34px;
    height: 20px;
    flex-shrink: 0;
    border-radius: 999px;
    background: var(--bg);
    border: 1px solid var(--line-2);
    transition: background 0.15s, border-color 0.15s;
  }
  .toggle .thumb {
    position: absolute;
    top: 1px;
    left: 1px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: var(--ink-dim);
    transition: transform 0.15s, background 0.15s;
  }
  .toggle input:focus-visible + .track {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .toggle input:checked + .track {
    background: color-mix(in srgb, var(--accent) 30%, var(--bg));
    border-color: var(--accent);
  }
  .toggle input:checked + .track .thumb {
    transform: translateX(14px);
    background: var(--accent);
  }
</style>
