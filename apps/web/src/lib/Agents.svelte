<script lang="ts">
  import { onMount, tick } from "svelte";
  import { fade, fly } from "svelte/transition";
  import {
    STATUSES,
    safeHttpUrl,
    type AgentClaim,
    type AgentDispatchQueueEntry,
    type AgentState,
  } from "@breadboard/api-client";
  import { ago, api, claimStale, errMsg, store, statusName } from "./store.svelte";
  import { prHrefForNumber } from "./prLinks";
  import StatusGlyph from "./ui/StatusGlyph.svelte";
  import Avatar from "./ui/Avatar.svelte";
  import Ring from "./ui/Ring.svelte";
  import UsageStats from "./UsageStats.svelte";
  import ActivityPanel from "./ActivityPanel.svelte";
  import { agentColor } from "./ui/colors";

  // Tick every 15s so relative heartbeats and stale badges age live; SSE
  // pushes claim/heartbeat/release events straight into store.agents.
  let now = $state(Date.now());
  let staleOnly = $state(false);
  let showHidden = $state(false);
  let showAbandoned = $state(false);
  let showStale = $state(false);
  let focus = $state<string | null>(null);
  let openAgentId = $state<string | null>(null);
  let copied = $state<string | null>(null);
  let panelEl: HTMLElement | undefined = $state();
  let draggingId = $state<string | null>(null);
  let dropTargetId = $state<string | null>(null);
  let rootDropOver = $state(false);
  let dragReason = $state<string | null>(null);
  let menuFor = $state<string | null>(null);
  let menuChoice = $state<string>("");
  let menuFilter = $state<string>("");
  let menuFilterEl: HTMLInputElement | undefined = $state();
  // BB-155 dispatch from the agent panel: issue key + note -> that agent.
  let panelDispatchKey = $state("");
  let panelDispatchNote = $state("");
  let panelDispatchBusy = $state(false);
  let panelDispatchMsg = $state<string | null>(null);

  async function submitPanelDispatch(event: SubmitEvent) {
    event.preventDefault();
    const target = allGroups.find((g) => g.id === openAgentId);
    const key = panelDispatchKey.trim().toUpperCase();
    if (!target || !key) return;
    panelDispatchBusy = true;
    panelDispatchMsg = null;
    try {
      await api.dispatchIssue(key, {
        agent_name: target.name,
        note: panelDispatchNote.trim() || undefined,
      });
      panelDispatchMsg = `Dispatched ${key} to ${target.name}.`;
      panelDispatchKey = "";
      panelDispatchNote = "";
      void store.loadAgents();
    } catch (e) {
      panelDispatchMsg = errMsg(e);
    } finally {
      panelDispatchBusy = false;
    }
  }

  // BB-156 launch form state. Machines and name suggestions load lazily on
  // first open so a plain roster visit never pays for the operator endpoints.
  let showLaunchForm = $state(false);
  let launchBusy = $state(false);
  let launchError = $state<string | null>(null);
  let launchDone = $state<string | null>(null);
  let launchMachines = $state<{ name: string; available: boolean }[]>([]);
  let nameSuggestions = $state<string[]>([]);
  let launchName = $state("");
  let launchMachine = $state("");
  let launchArea = $state("");
  let launchModel = $state("");
  let launchPrompt = $state("");
  let launchPersistent = $state(false);
  let launchRestart = $state("off");

  async function toggleLaunchForm() {
    showLaunchForm = !showLaunchForm;
    launchError = null;
    if (!showLaunchForm || (launchMachines.length && nameSuggestions.length)) return;
    try {
      const [machines, suggestions] = await Promise.all([
        api.listLaunchMachines(),
        api.launchNameSuggestions(),
      ]);
      launchMachines = machines;
      if (!launchMachine && machines.length) {
        launchMachine = machines.find((m) => m.available)?.name ?? machines[0].name;
      }
      nameSuggestions = suggestions.names;
    } catch (e) {
      launchError = e instanceof Error ? e.message : String(e);
    }
  }

  async function submitLaunch(event: SubmitEvent) {
    event.preventDefault();
    launchBusy = true;
    launchError = null;
    launchDone = null;
    try {
      const record = await api.launchAgent({
        agent_name: launchName.trim(),
        machine: launchMachine,
        area: launchArea.trim(),
        model: launchModel.trim(),
        opening_prompt: launchPrompt.trim(),
        persistent: launchPersistent,
        restart_policy: launchPersistent ? launchRestart : "off",
      });
      launchDone = `Launched ${record.agent_name} on ${record.machine} (session ${record.session_id ?? "pending"}).`;
      showLaunchForm = false;
    } catch (e) {
      // A recorded failure is already on the roster card; the form error is
      // the same reason so the operator does not have to hunt for it.
      launchError = e instanceof Error ? e.message : String(e);
    } finally {
      launchBusy = false;
      void store.loadAgents();
    }
  }

  onMount(() => {
    void store.loadAgents();
    void store.loadChatRooms().catch(() => {});
    const t = setInterval(() => {
      now = Date.now();
      void store.loadAgents();
      void store.loadChatRooms().catch(() => {});
    }, 15_000);
    return () => clearInterval(t);
  });

  const claims = $derived(store.agents);
  const work = $derived(claims.filter((c) => c.mode === "exclusive"));
  const queued = $derived(claims.filter((c) => c.mode === "intent"));
  const staleCount = $derived(work.filter((c) => claimStale(c.last_heartbeat, now)).length);
  const liveCount = $derived(work.length - staleCount);
  const liveSessions = $derived(store.roster.filter((r) => r.live).length);

  const tallies = $derived.by(() => {
    const t = { active: 0, review: 0, verifying: 0, blocked: 0, done: 0 };
    for (const c of work) {
      if (c.board_status === "done") t.done++;
      else if (c.state === "implementing" || c.state === "reworking" || c.state === "planned") t.active++;
      else if (c.state === "awaiting-review" || c.state === "awaiting-ci" || c.state === "awaiting-merge") t.review++;
      else if (c.state === "verifying") t.verifying++;
      else t.blocked++;
    }
    return t;
  });

  interface Group {
    id: string;
    name: string;
    login: string | null;
    message: string | null;
    claims: AgentClaim[];
    work: AgentClaim[];
    intents: AgentClaim[];
    done: number;
    live: number;
    stale: number;
    lastHeartbeat: string | null;
    sessionId: string | null;
    /** Human-readable OpenCode session title, when the plugin reported one. */
    sessionTitle: string | null;
    host: string | null;
    pid: number | null;
    presence: "live" | "stale" | "paused";
    /** Roster maintenance would remove this row. */
    abandoned: boolean;
    /** Why it qualifies, for the badge tooltip. */
    abandonedReason: string | null;
    paused: boolean;
    pausedBy: string | null;
    pausedAt: string | null;
    /** Automatic roster maintenance skips this row while it is pinned. */
    pinned: boolean;
    pinnedBy: string | null;
    pinnedAt: string | null;
    note: string | null;
    state: AgentState | null;
    lastSeen: string | null;
    hidden: boolean;
    hiddenBy: string | null;
    hiddenAt: string | null;
    parentSessionId: string | null;
    parentAgentName: string | null;
    orchestrator: string | null;
    orchestratorSessionId: string | null;
    /** Live exclusive claim budget for this name (per agent). */
    exclusiveLimit: number;
    /** Live exclusive claims across the orchestrator tree this name is in. */
    treeExclusive: number;
    /** Live exclusive claim budget for one orchestrator tree. */
    treeLimit: number;
    /** Latest launch (BB-156): chosen machine, area and model, when launched from the form. */
    launchMachine: string | null;
    launchArea: string | null;
    launchModel: string | null;
    persistent: boolean;
    restartPolicy: string | null;
    launchStatus: string | null;
    /** Latest launch failure reason, when the last attempt failed. */
    launchError: string | null;
    /** Active dispatches queueing work for this agent (BB-155), oldest first. */
    dispatches: AgentDispatchQueueEntry[];
  }

  // The roster is the union of sessions, profiles and claims, so a name with
  // no claim still gets a card: that is the idle-session case the human asked
  // for. The claim grid itself is unchanged.
  const allGroups = $derived.by(() => {
    const map = new Map<string, Group>();
    const ensure = (name: string): Group => {
      const id = name.trim().toLowerCase();
      let g = map.get(id);
      if (!g) {
        g = {
          id,
          name: id,
          login: null,
          message: null,
          claims: [],
          work: [],
          intents: [],
          done: 0,
          live: 0,
          stale: 0,
          lastHeartbeat: null,
          sessionId: null,
          sessionTitle: null,
          host: null,
          pid: null,
          presence: "stale",
          abandoned: false,
          abandonedReason: null,
          paused: false,
          pausedBy: null,
          pausedAt: null,
          pinned: false,
          pinnedBy: null,
          pinnedAt: null,
          note: null,
          state: null,
          lastSeen: null,
          hidden: false,
          hiddenBy: null,
          hiddenAt: null,
          parentSessionId: null,
          parentAgentName: null,
          orchestrator: null,
          orchestratorSessionId: null,
          exclusiveLimit: 10,
          treeExclusive: 0,
          treeLimit: 100,
          launchMachine: null,
          launchArea: null,
          launchModel: null,
          persistent: false,
          restartPolicy: null,
          launchStatus: null,
          launchError: null,
          dispatches: [],
        };
        map.set(id, g);
      }
      return g;
    };

    for (const c of claims) {
      const g = ensure(c.agent_name);
      g.claims.push(c);
      g.login ??= c.claimed_by_login;
      g.message ??= c.message;
      if (c.mode === "intent") g.intents.push(c);
      else {
        g.work.push(c);
        if (c.board_status === "done") g.done++;
        if (claimStale(c.last_heartbeat, now)) g.stale++;
        else g.live++;
      }
      if (!g.lastHeartbeat || c.last_heartbeat > g.lastHeartbeat) {
        g.lastHeartbeat = c.last_heartbeat;
        g.state = c.state;
        g.note = c.note;
      }
    }

    for (const r of store.roster) {
      const g = ensure(r.agent_name);
      g.login ??= r.login ?? null;
      g.message = r.message ?? g.message;
      g.sessionId = r.session_id ?? g.sessionId;
      g.sessionTitle = r.session_title ?? g.sessionTitle;
      g.host = r.host ?? g.host;
      g.pid = r.pid ?? g.pid;
      g.presence = r.status;
      g.abandoned = r.abandoned;
      g.abandonedReason = r.abandoned_reason ?? null;
      g.paused = r.paused;
      g.pausedBy = r.paused_by_login ?? null;
      g.pausedAt = r.paused_at ?? null;
      g.pinned = r.pinned;
      g.pinnedBy = r.pinned_by_login ?? null;
      g.pinnedAt = r.pinned_at ?? null;
      g.note = g.note ?? r.note ?? null;
      g.state = g.state ?? r.state ?? null;
      g.lastSeen = r.last_seen ?? g.lastSeen;
      g.hidden = r.hidden;
      g.hiddenBy = r.hidden_by_login ?? null;
      g.hiddenAt = r.hidden_at ?? null;
      g.parentSessionId = r.parent_session_id ?? null;
      g.parentAgentName = r.parent_agent_name ?? null;
      g.orchestrator = r.orchestrator ?? null;
      g.orchestratorSessionId = r.orchestrator_session_id ?? null;
      g.exclusiveLimit = r.exclusive_limit;
      g.treeExclusive = r.orchestrator_exclusive_count;
      g.treeLimit = r.orchestrator_exclusive_limit;
      g.launchMachine = r.launch_machine ?? g.launchMachine;
      g.launchArea = r.launch_area ?? g.launchArea;
      g.launchModel = r.launch_model ?? g.launchModel;
      g.persistent = r.persistent;
      g.restartPolicy = r.restart_policy ?? null;
      g.launchStatus = r.launch_status ?? null;
      g.launchError = r.launch_error ?? null;
      g.dispatches = r.dispatches ?? [];
      if (r.last_seen && (!g.lastHeartbeat || r.last_seen > g.lastHeartbeat)) {
        g.lastHeartbeat = r.last_seen;
      }
    }

    for (const g of map.values()) {
      g.claims.sort((a, b) => {
        const byStatus = STATUSES.indexOf(a.board_status) - STATUSES.indexOf(b.board_status);
        return byStatus !== 0 ? byStatus : a.key.localeCompare(b.key, undefined, { numeric: true });
      });
    }
    // Pinned cards sort above unpinned ones, because pinning is a deliberate
    // "keep this on the roster" choice. Within each half live sorts before
    // stale and paused stays last, matching the default hide rules.
    const rank = (g: Group) =>
      (g.pinned ? 0 : 3) + (g.paused ? 2 : g.presence === "live" ? 0 : 1);
    return [...map.values()].sort(
      (a, b) =>
        rank(a) - rank(b) ||
        b.work.length - a.work.length ||
        b.intents.length - a.intents.length ||
        a.name.localeCompare(b.name),
    );
  });

  const claimHolders = $derived(allGroups.filter((g) => g.work.length > 0).length);
  const idleSessions = $derived(allGroups.filter((g) => g.work.length === 0).length);
  const pausedCount = $derived(allGroups.filter((g) => g.paused).length);
  const pinnedGroups = $derived(allGroups.filter((g) => g.pinned));
  const pinnedCount = $derived(pinnedGroups.length);
  const hiddenGroups = $derived(allGroups.filter((g) => g.hidden));
  const hiddenCount = $derived(hiddenGroups.length);
  // All claim modes count here, matching the roster claim_count the hide
  // toast reports (BB-148): an intent-only hidden agent is still holding a
  // claim, and the header and the toast must agree about that.
  const hiddenWithClaims = $derived(hiddenGroups.filter((g) => g.claims.length > 0).length);
  const abandonedCount = $derived(allGroups.filter((g) => g.abandoned).length);
  // Roster presence, not claim heartbeat: a stale card has no live session
  // heartbeat at all, while a live claim can still sit on a stale name.
  const staleGroups = $derived(allGroups.filter((g) => g.presence === "stale"));
  const staleAgentCount = $derived(staleGroups.length);
  // Pinned cards always render, so the toggles count only the rows they can
  // still reveal. Otherwise "Show stale (N)" would advertise cards already on
  // screen and never change the count.
  const staleToggleCount = $derived(
    staleGroups.filter((g) => !g.pinned && !g.launchError && g.dispatches.length === 0).length,
  );
  const abandonedToggleCount = $derived(
    allGroups.filter((g) => g.abandoned && !g.pinned && !g.launchError && g.dispatches.length === 0).length,
  );
  // Choosing the Stale segment is an explicit request to see stale cards, so
  // it implies the Show stale toggle. Without this the hide-stale default
  // filters the very cards the segment exists to show.
  const staleVisible = $derived(showStale || staleOnly);

  interface AgentNode {
    group: Group;
    depth: number;
    children: AgentNode[];
    /** Direct children below the three-level cap, summarised as "N more". */
    overflow: Group[];
  }

  interface AgentSection {
    key: string;
    kind: "orchestrator" | "independent" | "unlinked";
    root: Group | null;
    rawParent: string | null;
    nodes: AgentNode[];
    directTotal: number;
    directLive: number;
    rootRendered: boolean;
  }

  const byId = $derived.by(() => {
    const map = new Map<string, Group>();
    for (const g of allGroups) map.set(g.id, g);
    return map;
  });

  // Hierarchy resolves the explicit parent name first (it survives a missing
  // session on either side), then the session id against another roster row.
  // A shared host or a busy neighbour never invents an edge here.
  const bySession = $derived.by(() => {
    const map = new Map<string, Group>();
    for (const g of allGroups) {
      if (g.sessionId && !map.has(g.sessionId)) map.set(g.sessionId, g);
    }
    return map;
  });

  const parentById = $derived.by(() => {
    const map = new Map<string, string>();
    for (const g of allGroups) {
      const parent = g.parentAgentName
        ? byId.get(g.parentAgentName.trim().toLowerCase())
        : g.parentSessionId
          ? bySession.get(g.parentSessionId)
          : undefined;
      if (parent && parent.id !== g.id) map.set(g.id, parent.id);
    }
    return map;
  });

  const childrenById = $derived.by(() => {
    const map = new Map<string, Group[]>();
    for (const g of allGroups) {
      const parentId = parentById.get(g.id);
      if (!parentId) continue;
      const list = map.get(parentId) ?? [];
      list.push(g);
      map.set(parentId, list);
    }
    return map;
  });

  // Orchestrator -> direct subagents. Counts include hidden cards: hiding is
  // display-only, so the relationship stays honest.
  const subagentCounts = $derived.by(() => {
    const counts = new Map<string, { total: number; live: number }>();
    for (const g of allGroups) {
      const parentId = parentById.get(g.id);
      const parent = parentId ? byId.get(parentId) : null;
      if (!parent) continue;
      const count = counts.get(parent.name) ?? { total: 0, live: 0 };
      count.total++;
      if (g.presence === "live" && !g.paused) count.live++;
      counts.set(parent.name, count);
    }
    return counts;
  });

  const orchestratorCount = $derived(
    allGroups.filter((g) => (childrenById.get(g.id)?.length ?? 0) > 0).length,
  );
  const subagentCount = $derived(allGroups.filter((g) => parentById.has(g.id)).length);
  const unlinkedGroups = $derived(
    allGroups.filter(
      (g) => (!!g.parentAgentName || !!g.parentSessionId) && !parentById.has(g.id),
    ),
  );
  const unlinkedCount = $derived(unlinkedGroups.length);

  // Focus keeps the whole subtree, not just direct children, so a nested
  // orchestrator can be inspected without losing its grandchildren.
  const focusTreeIds = $derived.by(() => {
    const ids = new Set<string>();
    if (!focus) return ids;
    const start = allGroups.find((g) => g.name === focus);
    if (!start) return ids;
    ids.add(start.id);
    const walk = (id: string, seen: Set<string>) => {
      for (const child of childrenById.get(id) ?? []) {
        if (seen.has(child.id)) continue;
        seen.add(child.id);
        ids.add(child.id);
        walk(child.id, seen);
      }
    };
    walk(start.id, new Set([start.id]));
    return ids;
  });

  const baseVisibleIds = $derived.by(() => {
    const ids = new Set<string>();
    for (const g of allGroups) {
      if (g.hidden && !showHidden && g.name !== focus) continue;
      // Abandoned is the narrower label for a stale, claimless card. Keep it on
      // its own toggle, but let "Show stale" reveal it too so neither toggle
      // is dead when every abandoned row is also stale. Pin overrides both
      // hide rules: a pinned row must stay on the roster and stay visible.
      if (g.abandoned && !showAbandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) continue;
      if (g.presence === "stale" && !g.abandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) continue;
      if (focus && !focusTreeIds.has(g.id)) continue;
      if (staleOnly && g.stale === 0 && g.name !== focus) continue;
      ids.add(g.id);
    }
    return ids;
  });

  // Keep a hidden orchestrator as a structural placeholder when a visible
  // child needs it, instead of letting that child float unlabelled.
  const keptIds = $derived.by(() => {
    const keep = new Set(baseVisibleIds);
    for (const id of baseVisibleIds) {
      let parent = parentById.get(id);
      const seen = new Set<string>([id]);
      while (parent && !seen.has(parent)) {
        keep.add(parent);
        seen.add(parent);
        parent = parentById.get(parent);
      }
    }
    return keep;
  });

  function canRenderCard(g: Group): boolean {
    if (!keptIds.has(g.id)) return false;
    if (g.hidden && !showHidden && g.name !== focus) return false;
    if (g.abandoned && !showAbandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) return false;
    if (g.presence === "stale" && !g.abandoned && !staleVisible && !g.pinned && !g.launchError && g.dispatches.length === 0 && g.name !== focus) return false;
    return true;
  }

  const shownCount = $derived(
    allGroups.filter((g) => canRenderCard(g)).length,
  );
  const focusSubagentCount = $derived(focus ? Math.max(0, focusTreeIds.size - 1) : 0);

  // Sections stack in roster order. Cards inside a section keep roster order
  // too, so heartbeats and refreshes never reshuffle the tree.
  const sections = $derived.by((): AgentSection[] => {
    type Descriptor =
      | { kind: "orchestrator"; root: Group }
      | { kind: "independent" }
      | { kind: "unlinked"; raw: string };

    const descriptors: Descriptor[] = [];
    const independent: Group[] = [];
    const unlinked = new Map<string, Group[]>();
    const unlinkedDescriptors = new Map<string, Descriptor>();
    let independentDescriptor: Descriptor | null = null;

    for (const g of allGroups) {
      if (!keptIds.has(g.id)) continue;
      const parentId = parentById.get(g.id);
      if (parentId && keptIds.has(parentId)) continue;
      const rawParent = g.parentSessionId && !parentId ? g.parentSessionId : null;
      if (rawParent) {
        let descriptor = unlinkedDescriptors.get(rawParent);
        if (!descriptor) {
          descriptor = { kind: "unlinked", raw: rawParent };
          unlinkedDescriptors.set(rawParent, descriptor);
          descriptors.push(descriptor);
        }
        const list = unlinked.get(rawParent) ?? [];
        list.push(g);
        unlinked.set(rawParent, list);
      } else if ((childrenById.get(g.id)?.length ?? 0) > 0) {
        descriptors.push({ kind: "orchestrator", root: g });
      } else {
        if (!independentDescriptor) {
          independentDescriptor = { kind: "independent" };
          descriptors.push(independentDescriptor);
        }
        independent.push(g);
      }
    }

    const makeNode = (
      group: Group,
      depth: number,
      path: Set<string>,
    ): AgentNode => {
      const node: AgentNode = { group, depth, children: [], overflow: [] };
      const kids = (childrenById.get(group.id) ?? []).filter(
        (child) => keptIds.has(child.id) && !path.has(child.id),
      );
      if (depth >= 3) {
        node.overflow = kids;
      } else {
        const next = new Set(path);
        next.add(group.id);
        node.children = kids.map((child) => makeNode(child, depth + 1, next));
      }
      return node;
    };

    return descriptors.map((descriptor): AgentSection => {
      if (descriptor.kind === "orchestrator") {
        const root = descriptor.root;
        const kids = childrenById.get(root.id) ?? [];
        return {
          key: `orch:${root.id}`,
          kind: "orchestrator",
          root,
          rawParent: null,
          nodes: [makeNode(root, 1, new Set([root.id]))],
          directTotal: kids.length,
          directLive: kids.filter((c) => c.presence === "live" && !c.paused).length,
          rootRendered: canRenderCard(root),
        };
      }
      if (descriptor.kind === "unlinked") {
        const groups = unlinked.get(descriptor.raw) ?? [];
        return {
          key: `unlinked:${descriptor.raw}`,
          kind: "unlinked",
          root: null,
          rawParent: descriptor.raw,
          nodes: groups.map((g) => makeNode(g, 1, new Set([g.id]))),
          directTotal: groups.length,
          directLive: 0,
          rootRendered: true,
        };
      }
      return {
        key: "independent",
        kind: "independent",
        root: null,
        rawParent: null,
        nodes: independent.map((g) => makeNode(g, 1, new Set([g.id]))),
        directTotal: independent.length,
        directLive: 0,
        rootRendered: true,
      };
    });
  });

  const selected = $derived(allGroups.find((g) => g.id === openAgentId));
  const selectedSubagents = $derived(
    selected ? subagentCounts.get(selected.name) : undefined,
  );
  const selectedDm = $derived(selected ? store.dmRoomFor(selected.name) : undefined);
  const selectedDmUnread = $derived(selectedDm?.unread ?? 0);
  const selectedDmHref = $derived(selected ? store.chatDmHref(selected.name) : "");
  const selectedDmUrl = $derived(
    selected ? new URL(selectedDmHref, location.origin).toString() : "",
  );

  function openAgent(g: Group) {
    openAgentId = g.id;
    // The DM may have been created or read since the page loaded.
    void store.loadChatRooms().catch(() => {});
  }

  /** Land on the DM with this agent; Chat opens or creates it. */
  function messageAgent(g: Group) {
    store.openAgentDm(g.name);
    closeAgent();
  }

  async function copyDmLink() {
    if (!selected) return;
    try {
      await navigator.clipboard.writeText(selectedDmUrl);
      copied = selectedDmUrl;
      setTimeout(() => {
        if (copied === selectedDmUrl) copied = null;
      }, 1500);
    } catch {
      /* the link is still selectable and copyable by hand */
    }
  }

  function focusOn(name: string | null) {
    if (!name) return;
    focus = name;
    staleOnly = false;
    closeAgent();
  }

  function clearFocus() {
    focus = null;
  }

  function closeAgent() {
    openAgentId = null;
  }

  function openIssue(key: string) {
    store.selectedKey = key;
    openAgentId = null;
  }

  // The activity panel links chat entries back to the room and message.
  function openActivityChat(room: number, message: number | null) {
    store.view = "chat";
    store.chatFocus = { room, message };
    openAgentId = null;
  }

  async function copySession(id: string | null) {
    if (!id) return;
    try {
      await navigator.clipboard.writeText(id);
      copied = id;
      setTimeout(() => (copied = null), 1500);
    } catch {
      /* selection still works without the clipboard API */
    }
  }

  async function killGroup(g: Group) {
    const ok = window.confirm(
      `Kill ${g.name}?\n\nThis removes the agent completely: its claims are released, its roster card and profile disappear, and the name is freed. This cannot be undone.`,
    );
    if (ok) await store.killAgent(g.name);
  }

  async function pauseGroup(g: Group) {
    await store.pauseAgent(g.name);
  }

  async function resumeGroup(g: Group) {
    await store.resumeAgent(g.name);
  }

  async function pinGroup(g: Group) {
    await store.pinAgent(g.name);
  }

  async function unpinGroup(g: Group) {
    await store.unpinAgent(g.name);
  }

  async function hideGroup(g: Group) {
    await store.hideAgent(g.name);
  }

  async function unhideGroup(g: Group) {
    await store.unhideAgent(g.name);
  }

  /** True when `candidateId` sits below `ancestorId` in the current tree. */
  function isDescendant(candidateId: string, ancestorId: string): boolean {
    const seen = new Set<string>();
    let current = parentById.get(candidateId);
    while (current && !seen.has(current)) {
      if (current === ancestorId) return true;
      seen.add(current);
      current = parentById.get(current);
    }
    return false;
  }

  /** The agents this card may be dropped on. Removed agents are absent from the
   *  roster, hidden ones keep working, and a descendant would close a cycle.
   *  Any card is a target: the hierarchy edge no longer needs a session id. */
  function orchestratorOptions(g: Group): Group[] {
    return allGroups
      .filter((o) => o.id !== g.id && !isDescendant(o.id, g.id))
      .sort((a, b) => a.name.localeCompare(b.name));
  }

  /** Menu choices split so the agents someone most likely wants come first:
   *  available targets (not hidden, not paused) in the first group, the rest
   *  still listed under a labelled group instead of silently vanishing. The
   *  filter narrows by name, but the current parent always stays listed so
   *  applying an unfiltered-looking menu can never drop it by accident. */
  function orchestratorOptionGroups(g: Group): Array<{ label: string; options: Group[] }> {
    const query = menuFilter.trim().toLowerCase();
    const currentId = parentById.get(g.id) ?? "";
    const candidates = orchestratorOptions(g).filter(
      (o) => !query || o.name.includes(query) || o.id === currentId,
    );
    const groups: Array<{ label: string; options: Group[] }> = [
      { label: "Available", options: candidates.filter((o) => !o.hidden && !o.paused) },
      { label: "Hidden or paused", options: candidates.filter((o) => o.hidden || o.paused) },
    ];
    return groups.filter((group) => group.options.length > 0);
  }

  function orchestratorOptionLabel(option: Group, currentId: string): string {
    const suffixes: string[] = [];
    if (option.id === currentId) suffixes.push("current");
    if (option.hidden) suffixes.push("hidden");
    if (option.paused) suffixes.push("paused");
    return suffixes.length ? `${option.name} (${suffixes.join(", ")})` : option.name;
  }

  function focusMenuButton(g: Group) {
    document
      .querySelector<HTMLElement>(`[data-agent="${g.id}"] .card-menu-btn`)
      ?.focus();
  }

  /** Close the card menu and give focus back to the button that opened it.
   *  Used by Escape, Cancel, Apply and Clear alike, so keyboard focus never
   *  falls to the page body when the popover unmounts under it. */
  function closeMenu(g: Group, returnFocus = true) {
    menuFor = null;
    menuFilter = "";
    if (returnFocus) {
      void tick().then(() => focusMenuButton(g));
    }
  }

  function onMenuKeydown(e: KeyboardEvent, g: Group) {
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      closeMenu(g);
    }
  }

  function openMenu(g: Group) {
    if (menuFor === g.id) {
      closeMenu(g, false);
      return;
    }
    menuFor = g.id;
    menuChoice = parentById.get(g.id) ?? "";
    menuFilter = "";
    // Move focus into the popover: the filter first, so a keyboard user can
    // type to narrow a long roster before needing the select at all.
    void tick().then(() => menuFilterEl?.focus());
  }

  function applyMenu(g: Group) {
    const target = menuChoice || null;
    closeMenu(g);
    void moveAgent(g.id, target);
  }

  /** Explicit non-drag path for the one action that used to need a drop on the
   *  page-top target: make this card top level. Works with mouse, keyboard and
   *  touch because it is a menu button, not a drag. */
  function clearMenuParent(g: Group) {
    closeMenu(g);
    void moveAgent(g.id, null);
  }

  /** Why a drop on `targetId` is refused, or null when it is allowed. */
  function dropRefusal(sourceId: string, targetId: string): string | null {
    const source = byId.get(sourceId);
    const target = byId.get(targetId);
    if (!source || !target) return null;
    if (source.id === target.id) {
      return `Can't move ${source.name} under itself: that would create a cycle`;
    }
    if (isDescendant(target.id, source.id)) {
      return `Can't move ${source.name} under ${target.name}: that would create a cycle`;
    }
    return null;
  }

  /** Move one agent under another, or to the top level when `targetId` is
   *  null. A cycle is refused before the request so the message is immediate;
   *  the server enforces the same rule. Neither side needs a session id. */
  async function moveAgent(sourceId: string, targetId: string | null) {
    const source = byId.get(sourceId);
    if (!source) return;
    let target: Group | undefined;
    if (targetId) {
      target = byId.get(targetId);
      if (!target) {
        store.flash(`Can't move ${source.name}: that agent is no longer on the roster`);
        return;
      }
      const refusal = dropRefusal(source.id, target.id);
      if (refusal) {
        store.flash(refusal);
        return;
      }
    }
    draggingId = null;
    dropTargetId = null;
    dragReason = null;
    rootDropOver = false;
    await store.setAgentOrchestrator(source.name, target?.name ?? null);
  }

  function startDrag(e: DragEvent, g: Group) {
    // The hierarchy edge is organisational, so every card can be dragged even
    // when its OpenCode session is unknown.
    draggingId = g.id;
    dragReason = null;
    menuFor = null;
    e.dataTransfer?.setData("text/plain", g.id);
    if (e.dataTransfer) e.dataTransfer.effectAllowed = "move";
  }

  function overCard(e: DragEvent, g: Group) {
    if (!draggingId) return;
    // Keep accepting the event even for a refused target so the drop runs and
    // the reason reaches a toast instead of the drop silently never firing.
    e.preventDefault();
    e.stopPropagation();
    const refusal = dropRefusal(draggingId, g.id);
    if (refusal) {
      dropTargetId = null;
      dragReason = refusal;
      if (e.dataTransfer) e.dataTransfer.dropEffect = "none";
      return;
    }
    dropTargetId = g.id;
    dragReason = null;
    if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
  }

  function dropOnCard(e: DragEvent, g: Group) {
    e.preventDefault();
    e.stopPropagation();
    const source = e.dataTransfer?.getData("text/plain") || draggingId;
    const refusal = source ? dropRefusal(source, g.id) : null;
    dropTargetId = null;
    dragReason = null;
    if (!source) return;
    if (refusal) {
      store.flash(refusal);
      return;
    }
    void moveAgent(source, g.id);
  }

  function dropOnRoot(e: DragEvent) {
    e.preventDefault();
    rootDropOver = false;
    dragReason = null;
    const source = e.dataTransfer?.getData("text/plain") || draggingId;
    if (source) void moveAgent(source, null);
  }

  function endDrag() {
    draggingId = null;
    dropTargetId = null;
    dragReason = null;
    rootDropOver = false;
  }

  $effect(() => {
    // A menu belongs to the card that opened it; close it when that card is
    // filtered out from under the popover.
    if (menuFor && !byId.has(menuFor)) menuFor = null;
  });

  // Elements the Tab trap may move through. Queried live because the panel
  // grows activity rows and swaps Pause/Resume style buttons while open.
  const FOCUSABLE =
    'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
  let returnFocus: HTMLElement | null = null;
  let wasPanelOpen = false;

  function panelFocusables(): HTMLElement[] {
    if (!panelEl) return [];
    return Array.from(panelEl.querySelectorAll<HTMLElement>(FOCUSABLE)).filter(
      (el) => el.getClientRects().length > 0,
    );
  }

  /** Another modal (the release handoff, for example) stacked above this one
   *  owns the keyboard while it is visible. */
  function stackedDialogOpen(): boolean {
    return [...document.querySelectorAll<HTMLElement>('[role="dialog"]')].some(
      (dialog) => dialog !== panelEl && dialog.getClientRects().length > 0,
    );
  }

  // BB-244: the panel is aria-modal, so the keyboard must behave like it.
  // Remember the card that opened it and give focus back when it closes;
  // Escape, the close button and the scrim all take this path.
  $effect(() => {
    const open = !!selected;
    if (open === wasPanelOpen) return;
    wasPanelOpen = open;
    if (open) {
      returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      return;
    }
    const target = returnFocus?.isConnected ? returnFocus : null;
    returnFocus = null;
    void tick().then(() => target?.focus());
  });

  $effect(() => {
    if (!selected) return;
    queueMicrotask(() => panelEl?.focus());
    const onKey = (e: KeyboardEvent) => {
      if (stackedDialogOpen()) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        closeAgent();
        return;
      }
      if (e.key !== "Tab") return;
      const items = panelFocusables();
      if (!items.length) {
        e.preventDefault();
        panelEl?.focus();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      const inside = active instanceof Node && panelEl?.contains(active);
      if (e.shiftKey) {
        if (!inside || active === first || active === panelEl) {
          e.preventDefault();
          last.focus();
        }
      } else if (!inside || active === last) {
        e.preventDefault();
        first.focus();
      }
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  });
</script>

{#snippet claimRow(c: (typeof claims)[number])}
  {@const stale = c.mode === "exclusive" && claimStale(c.last_heartbeat, now)}
  {@const issueForPr = store.issueByKey(c.key)}
  {@const pr = safeHttpUrl(c.pr_url) ?? (c.pr_number && issueForPr ? prHrefForNumber(issueForPr, String(c.pr_number), store.project(issueForPr.project_id)) : null)}
  <div class="row" class:stale class:intent={c.mode === "intent"}>
    <StatusGlyph status={c.board_status} size={12} />
    <button class="key" onclick={() => openIssue(c.key)} title="Open {c.key}">{c.key}</button>
    {#if c.mode === "intent"}<span class="queued-pill">queued</span>{/if}
    <span class="title" title={c.issue_title}>{c.issue_title}</span>
    <span class="state {c.state === 'blocked' || c.state === 'needs-user' ? 'bad' : c.state === 'done' ? 'ok' : c.state.startsWith('awaiting') || c.state === 'verifying' ? 'warn' : 'idle'}">
      {c.state.replace(/-/g, " ")}
    </span>
    {#if stale}
      <span class="stale-pill" title="Last heartbeat {ago(c.last_heartbeat, now)}; claim may be abandoned">
        <svg class="clock" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 4.8V8l2.2 1.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
        stale
      </span>
    {/if}
    {#if pr}
      <a class="chip-pr" href={pr} target="_blank" rel="noreferrer" title="Pull request">
        <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="4" cy="3.5" r="1.6" fill="none" stroke="currentColor" stroke-width="1.3" /><circle cx="4" cy="12.5" r="1.6" fill="none" stroke="currentColor" stroke-width="1.3" /><circle cx="12" cy="12.5" r="1.6" fill="none" stroke="currentColor" stroke-width="1.3" /><path d="M4 5.1v5.8M12 10.9V6.5a2 2 0 0 0-2-2H7.5m1.5-2-2 2 2 2" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round" /></svg>
        PR{c.pr_number ? ` #${c.pr_number}` : ""}
      </a>
    {:else if c.branch}
      <span class="chip-branch" title="Branch">
        <svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="4.5" cy="3.5" r="1.6" fill="none" stroke="currentColor" stroke-width="1.3" /><circle cx="4.5" cy="12.5" r="1.6" fill="none" stroke="currentColor" stroke-width="1.3" /><circle cx="11.5" cy="6" r="1.6" fill="none" stroke="currentColor" stroke-width="1.3" /><path d="M4.5 5.1v5.8M11.5 7.6c0 2.2-2 2.6-4.6 3.3" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" /></svg>
        {c.branch}
      </span>
    {/if}
    <span
      class="hb"
      class:stale
      title={stale
        ? `Last heartbeat ${ago(c.last_heartbeat, now)}; claim may be abandoned`
        : `Last heartbeat ${ago(c.last_heartbeat, now)} ago`}
    >
      {#if stale}
        <svg class="clock" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 4.8V8l2.2 1.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
      {:else}
        <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M1.5 8h3l1.7-4 2.6 8 1.7-4h4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" /></svg>
      {/if}
      {ago(c.last_heartbeat, now)}
    </span>
    <span class="acts">
      <button class="btn sm" onclick={() => openIssue(c.key)}>Open</button>
      {#if c.claimed_by === store.me?.id}
        <button class="btn sm danger" onclick={() => void store.releaseById(c.id)}>Release</button>
      {/if}
    </span>
  </div>
{/snippet}

{#snippet agentCard(g: Group)}
  {@const ownerDiffers = g.login != null && g.login !== store.me?.login}
  {@const direct = childrenById.get(g.id) ?? []}
  {@const isOrchestrator = direct.length > 0}
  {@const parentId = parentById.get(g.id)}
  {@const parent = parentId ? byId.get(parentId) : null}
  {@const unlinkedParent = !parent ? (g.parentAgentName ?? g.parentSessionId) : null}
  {@const directLive = direct.filter((c) => c.presence === "live" && !c.paused).length}
  <!-- The card is a group, not a button (BB-148): it contains real nested
       controls (dispatch chips, Unhide, Pin, the card menu), and some
       assistive tech flattens descendants of a button role so those
       controls disappear. Click and Enter/Space still open the agent via
       the handlers below, with the existing focus-visible style. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_noninteractive_element_interactions -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
  <div
    class="agent-card"
    class:stale={g.stale > 0}
    class:paused={g.paused}
    class:pinned={g.pinned}
    class:hidden={g.hidden}
    class:orchestrator={isOrchestrator}
    class:subagent-card={!!parent || !!unlinkedParent}
    class:dragging={draggingId === g.id}
    class:drop-target={dropTargetId === g.id}
    style="--agent:{agentColor(g.name)}"
    data-agent={g.id}
    data-claims={g.work.length}
    data-hidden={g.hidden}
    data-pinned={g.pinned}
    data-role={isOrchestrator ? "orchestrator" : parent ? "subagent" : unlinkedParent ? "unlinked" : "solo"}
    data-parent={parent?.name ?? ""}
    data-direct-subagents={direct.length}
    data-session={g.sessionId ?? ""}
    role="group"
    tabindex="0"
    draggable={true}
    ondragstart={(e) => startDrag(e, g)}
    ondragend={endDrag}
    ondragover={(e) => overCard(e, g)}
    ondragleave={() => {
      if (dropTargetId === g.id) dropTargetId = null;
    }}
    ondrop={(e) => dropOnCard(e, g)}
    onclick={() => openAgent(g)}
    onkeydown={(e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        openAgent(g);
      }
    }}
    aria-label="Open {g.name}, {isOrchestrator ? 'orchestrator, ' : parent ? 'subagent, ' : ''}{g.work.length} issues, {g.presence}{parent ? `, under ${parent.name}` : ''}{g.hidden ? ', hidden' : ''}{g.pinned ? `, pinned${g.pinnedBy ? ` by ${g.pinnedBy}` : ''}` : ''}"
  >
    <header class="acheck">
      <Avatar name={g.name} />
      <div class="aid">
        {#if isOrchestrator}
          <span class="tag role-badge orch">orchestrator</span>
        {:else if parent}
          <span class="tag role-badge sub">subagent</span>
        {:else if unlinkedParent}
          <span class="tag role-badge unlinked">unlinked</span>
        {/if}
        <span class="aname" title={g.name}>{g.name}</span>
        {#if g.sessionTitle}
          <span class="asession" title={g.sessionId ? `${g.sessionTitle} · ${g.sessionId}` : g.sessionTitle}>
            {g.sessionTitle}
          </span>
        {/if}
        {#if g.message}<span class="amessage" title={g.message}>{g.message}</span>{/if}
        {#if ownerDiffers}<span class="alogin">{g.login}</span>{/if}
      </div>
      <span class="badges">
        {#if isOrchestrator}
          <span
            class="tag subagent-badge"
            title="{directLive} live of {direct.length} direct subagent{direct.length === 1 ? '' : 's'}"
          >{directLive} live</span>
        {/if}
        {#if g.hidden}
          <span class="tag hidden-badge" title="Hidden from the default view; claims and chat identity remain">hidden</span>
        {/if}
        {#if g.pinned}
          <span
            class="tag pinned-badge"
            title="Pinned{g.pinnedBy ? ` by ${g.pinnedBy}` : ''}; automatic roster cleanup never removes this row. Kill still does."
          >pinned</span>
        {/if}
        {#if g.abandoned}
          <span class="tag idle-badge" title={g.abandonedReason ?? "No claims, chat or reviews and idle past the prune window"}>abandoned</span>
        {/if}
        {#if g.paused}
          <span class="tag paused-badge" title="Claims kept; new claims blocked until resumed">paused</span>
        {:else if g.stale > 0}
          <span class="tag stale-badge" title="No heartbeat for a while; these claims may be abandoned">
            <svg class="clock" viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6" fill="none" stroke="currentColor" stroke-width="1.4" /><path d="M8 4.8V8l2.2 1.4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" /></svg>
            {g.stale}
          </span>
        {:else if g.presence === "stale"}
          <span class="tag idle-badge" title="No recent heartbeat">stale</span>
        {/if}
        {#if g.intents.length}<span class="tag queued-badge" title="Queued intents">{g.intents.length} queued</span>{/if}
      </span>
    </header>

    {#if g.dispatches.length}
      <div class="dispatch-queue" aria-label="Dispatched work queue">
        <span class="dq-label">queued dispatch</span>
        {#each g.dispatches as d (d.dispatch_id)}
          <button
            type="button"
            class="dq-chip"
            title="{d.issue_key}: {d.issue_title}{d.note ? ` · ${d.note}` : ''} (dispatched by {d.dispatched_by_agent_name ?? d.dispatched_by_login ?? 'someone'})"
            onclick={(e) => { e.stopPropagation(); openIssue(d.issue_key); }}
          >{d.issue_key}</button>
        {/each}
      </div>
    {/if}

    {#if g.launchStatus === "failed" && g.launchError}
      <p class="launch-failed" role="alert" title="Latest launch attempt failed">
        Launch failed on {g.launchMachine ?? "the chosen machine"}: {g.launchError}
      </p>
    {:else if g.launchMachine || g.launchModel || g.launchArea || g.persistent}
      <p class="launch-meta">
        {#if g.launchMachine}<span class="launch-chip" title="Launched on machine">{g.launchMachine}</span>{/if}
        {#if g.launchModel}<span class="launch-chip" title="Model">{g.launchModel}</span>{/if}
        {#if g.launchArea}<span class="launch-chip" title="Area">{g.launchArea}</span>{/if}
        {#if g.persistent}<span class="launch-chip persistent" title="Persistent agent{g.restartPolicy && g.restartPolicy !== 'off' ? `, restart policy ${g.restartPolicy}` : ''}">persistent{g.restartPolicy && g.restartPolicy !== "off" ? ` · restart ${g.restartPolicy}` : ""}</span>{/if}
      </p>
    {/if}

    {#if unlinkedParent}
      <span class="rel-raw" title="Parent session {unlinkedParent} is not a registered roster entry">
        parent <code>{unlinkedParent}</code>
      </span>
    {/if}

    {#if g.claims.length}
      <div class="tiles" aria-hidden="true">
        {#each g.claims as c (c.id)}
          {@const stale = c.mode === "exclusive" && claimStale(c.last_heartbeat, now)}
          <span
            class="tile t-{c.board_status}"
            class:intent={c.mode === "intent"}
            class:stale
            title="{c.key} · {c.issue_title} · {c.board_status}{c.mode === 'intent' ? ' (queued)' : ''}{stale ? ' · stale' : ''}"
          >{c.key}</span>
        {/each}
      </div>
    {:else}
      <div class="idle-line">
        <span class="idle-dot" class:live={g.presence === "live"}></span>
        idle session{g.sessionId ? ` · ${g.sessionId}` : ""}
      </div>
    {/if}

    <footer class="afoot">
      <span class="counts">{g.work.length} issue{g.work.length === 1 ? "" : "s"}</span>
      <span
        class="budget"
        class:warn={g.exclusiveLimit > 0 && g.work.length * 5 >= g.exclusiveLimit * 4}
        class:full={g.exclusiveLimit > 0 && g.work.length >= g.exclusiveLimit}
        title="Live exclusive claims: {g.work.length} of {g.exclusiveLimit} allowed per agent"
      >{g.work.length}/{g.exclusiveLimit}</span>
      {#if isOrchestrator}
        <span
          class="budget tree"
          class:warn={g.treeLimit > 0 && g.treeExclusive * 5 >= g.treeLimit * 4}
          class:full={g.treeLimit > 0 && g.treeExclusive >= g.treeLimit}
          title="Live exclusive claims across this orchestrator and its subagents: {g.treeExclusive} of {g.treeLimit}"
        >tree {g.treeExclusive}/{g.treeLimit}</span>
      {/if}
      {#if g.work.length}
        <span class="completion">
          <Ring done={g.done} total={g.work.length} color={agentColor(g.name)} size={14} />
          <b>{g.done}</b><span class="cslash">/</span>{g.work.length} done
        </span>
      {:else}
        <span class="completion muted">{g.intents.length ? "queued only" : "idle session"}</span>
      {/if}
      <span class="gtick" title={g.lastHeartbeat ?? "no heartbeat"}>
        {g.lastHeartbeat ? ago(g.lastHeartbeat, now) : "no heartbeat"}
      </span>
      {#if g.hidden}
        <button
          class="btn sm unhide-card"
          onclick={(e) => {
            e.stopPropagation();
            void unhideGroup(g);
          }}
          onkeydown={(e) => e.stopPropagation()}
        >Unhide</button>
      {/if}
      <button
        class="btn sm pin-card"
        class:on={g.pinned}
        title={g.pinned
          ? `Pinned${g.pinnedBy ? ` by ${g.pinnedBy}` : ''}: roster cleanup skips this row. Unpin to let it age out.`
          : "Pin so roster cleanup never removes this row. Kill is still explicit."}
        onclick={(e) => {
          e.stopPropagation();
          void (g.pinned ? unpinGroup(g) : pinGroup(g));
        }}
        onkeydown={(e) => e.stopPropagation()}
      >{g.pinned ? "Unpin" : "Pin"}</button>
      <span class="card-menu-wrap">
        <button
          class="btn ghost sm card-menu-btn"
          aria-label="Actions for {g.name}"
          aria-expanded={menuFor === g.id}
          aria-haspopup="dialog"
          aria-controls="card-menu-{g.id}"
          title="Card actions"
          onclick={(e) => {
            e.stopPropagation();
            openMenu(g);
          }}
          onkeydown={(e) => onMenuKeydown(e, g)}
        >⋮</button>
        {#if menuFor === g.id}
          <div
            class="card-menu"
            id="card-menu-{g.id}"
            role="dialog"
            tabindex="-1"
            aria-label="Actions for {g.name}: set orchestrator"
            onclick={(e) => e.stopPropagation()}
            onkeydown={(e) => onMenuKeydown(e, g)}
          >
            <label class="menu-label" for="card-orchestrator-{g.id}">Set orchestrator</label>
            <p class="menu-current">
              Current: {parent ? parent.name : "top level"}
            </p>
            <input
              class="menu-filter"
              type="search"
              placeholder="Filter agents"
              aria-label="Filter agents by name"
              bind:value={menuFilter}
              bind:this={menuFilterEl}
            />
            <select id="card-orchestrator-{g.id}" class="menu-select" bind:value={menuChoice}>
              <option value="">Top level</option>
              {#each orchestratorOptionGroups(g) as group (group.label)}
                <optgroup label={group.label}>
                  {#each group.options as option (option.id)}
                    <option value={option.id}>{orchestratorOptionLabel(option, parentId ?? "")}</option>
                  {/each}
                </optgroup>
              {/each}
            </select>
            <span class="menu-actions">
              <button class="btn sm" onclick={() => applyMenu(g)}>Apply</button>
              <button class="btn ghost sm" onclick={() => closeMenu(g)}>Cancel</button>
            </span>
            {#if parentId}
              <button
                class="btn ghost sm menu-clear"
                title="Clear the orchestrator and make {g.name} top level"
                onclick={() => clearMenuParent(g)}
              >Clear orchestrator</button>
            {/if}
          </div>
        {/if}
      </span>
    </footer>
  </div>
{/snippet}

{#snippet hiddenGroup(g: Group)}
  {@const kids = childrenById.get(g.id) ?? []}
  <div class="hidden-group" data-hidden-group={g.id} data-reason={g.hidden ? "hidden" : "stale"}>
    <span class="tag role-badge orch">orchestrator</span>
    <b class="group-name">{g.name}</b>
    <span class="tag hidden-badge">{g.hidden ? "hidden" : "stale"}</span>
    <span class="group-meta">{kids.length} subagent{kids.length === 1 ? "" : "s"} still shown</span>
    <span class="grow"></span>
    <button class="btn ghost sm" onclick={() => focusOn(g.name)}>Focus</button>
    {#if g.hidden}
      <button class="btn ghost sm" onclick={() => void unhideGroup(g)}>Unhide</button>
    {/if}
  </div>
{/snippet}

{#snippet subtree(node: AgentNode)}
  <div class="node" data-node={node.group.id} data-depth={node.depth}>
    {#if canRenderCard(node.group)}
      {@render agentCard(node.group)}
    {:else}
      {@render hiddenGroup(node.group)}
    {/if}
    {#if node.children.length}
      <div class="inset" data-inset-depth={node.depth}>
        <div class="cardgrid">
          {#each node.children as child (child.group.id)}
            {@render subtree(child)}
          {/each}
        </div>
      </div>
    {/if}
    {#if node.overflow.length}
      <div class="overflow-note" data-overflow-for={node.group.id}>
        <span>{node.overflow.length} more under <b>{node.group.name}</b></span>
        <button class="btn ghost sm" onclick={() => focusOn(node.group.name)}>View</button>
      </div>
    {/if}
  </div>
{/snippet}

<div class="pad wide wrap">
  <div class="row">
    <b class="plabel">{tallies.done} of {work.length} done</b>
    <span class="tag plive" class:off={!store.connected || !!store.agentsError} style="--c:{!store.connected || store.agentsError ? "var(--danger)" : "var(--ok)"}">{store.agentsError ? "roster offline" : store.connected ? "live" : "reconnecting"}</span>
    <span class="faint widget-line" title="Server roll-up, same shape as the opencode bb-status widget">{store.agentLine || "No active agent claims"}</span>
  </div>
  <div class="bar progress" role="progressbar" aria-valuenow={tallies.done} aria-valuemin={0} aria-valuemax={work.length}>
    <i style="width:{work.length ? (tallies.done / work.length) * 100 : 0}%;background:var(--done)"></i>
  </div>
  {#if allGroups.length}
    <div class="tallies mini stats">
        <div class="stat"><b>{shownCount}</b><span>shown</span></div>
        <div class="stat" class:live={liveSessions > 0}><b>{liveSessions}</b><span>live</span></div>
        <div class="stat" class:warn={staleAgentCount > 0}><b>{staleAgentCount}</b><span>stale</span></div>
        <div class="stat" class:warn={abandonedCount > 0}><b>{abandonedCount}</b><span>abandoned</span></div>
        <div class="stat" class:warn={hiddenCount > 0}><b>{hiddenCount}</b><span>hidden</span></div>
        <div class="stat" class:live={pinnedCount > 0}><b>{pinnedCount}</b><span>pinned</span></div>
        <div class="stat"><b>{orchestratorCount}</b><span>orchestrators</span></div>
        <div class="stat"><b>{subagentCount}</b><span>subagents</span></div>
        <div class="stat" class:warn={unlinkedCount > 0}><b>{unlinkedCount}</b><span>unlinked</span></div>
        <div class="stat"><b>{claimHolders}</b><span>claim holders</span></div>
        <div class="stat"><b>{tallies.active}</b><span>active</span></div>
        <div class="stat"><b>{tallies.review}</b><span>review</span></div>
        <div class="stat" class:bad={tallies.blocked > 0}><b>{tallies.blocked}</b><span>blocked</span></div>
        <div class="stat" class:warn={pausedCount > 0}><b>{pausedCount}</b><span>paused</span></div>
    </div>
  {/if}
  {#if dragReason}
    <p class="drag-reason" role="status" aria-live="polite">{dragReason}</p>
  {/if}

  {#if store.agentsError}
    <div class="roster-error" role="alert" data-roster-error>
      <span>
        Couldn't load the agent roster: {store.agentsError}{sections.length ? " · showing the last known roster" : ""}
      </span>
      <button class="btn ghost sm" onclick={() => void store.loadAgents()}>Retry</button>
    </div>
  {/if}

  <div class="row toolbar">
      <button class:on={!staleOnly} onclick={() => (staleOnly = false)}>
        All
      </button>
      <button class:on={staleOnly} onclick={() => (staleOnly = true)}>
        Stale claims {staleCount}
      </button>
    <button
      class="hidden-toggle"
      class:on={showHidden}
      aria-pressed={showHidden}
      title={hiddenCount
        ? `${hiddenCount} hidden agent${hiddenCount === 1 ? "" : "s"}${hiddenWithClaims ? `, ${hiddenWithClaims} still hold claims` : ""}`
        : "No hidden agents"}
      onclick={() => (showHidden = !showHidden)}
    >
      {showHidden ? "Showing hidden" : "Show hidden"} {hiddenCount}
    </button>
    <button
      class="hidden-toggle stale-toggle"
      class:on={showStale}
      aria-pressed={showStale}
      title={staleAgentCount
        ? `${staleAgentCount} stale agent${staleAgentCount === 1 ? "" : "s"}: no session heartbeat inside the live window. Pinned stale cards stay visible; the rest are hidden by default and roster maintenance reaps their old claims.`
        : "No stale agents"}
      onclick={() => (showStale = !showStale)}
    >
      {showStale ? "Showing stale" : "Show stale"} {staleToggleCount}
    </button>
    <button
      class="hidden-toggle abandoned-toggle"
      class:on={showAbandoned}
      aria-pressed={showAbandoned}
      title={abandonedCount
        ? `${abandonedCount} abandoned agent${abandonedCount === 1 ? "" : "s"}: no claims, chat or reviews, idle past the prune window. Pinned rows are never removed; unpinned rows go on the next maintenance pass.`
        : "No abandoned agents"}
      onclick={() => (showAbandoned = !showAbandoned)}
    >
      {showAbandoned ? "Showing abandoned" : "Show abandoned"} {abandonedToggleCount}
    </button>
    {#if focus}
      <span class="focus-banner">
        <span>
          Focused on <b>{focus}</b> · {focusSubagentCount}
          subagent{focusSubagentCount === 1 ? "" : "s"} in this tree
        </span>
        <button class="btn ghost sm" onclick={clearFocus}>Clear</button>
      </span>
    {/if}
    <span class="grow"></span>
    <span class="live-note live-sum">{shownCount} shown · {staleAgentCount} stale · {hiddenCount} hidden{#if hiddenWithClaims}{' '}({hiddenWithClaims} still hold{hiddenWithClaims === 1 ? "s" : ""} claims){/if} · {pinnedCount} pinned · {liveSessions} live · {liveCount} claims heartbeating · {idleSessions} idle</span>
    <button onclick={() => void store.loadAgents()}>Refresh</button>
    <button
      class="primary"
      aria-expanded={showLaunchForm}
      onclick={() => void toggleLaunchForm()}
    >New agent</button>
  </div>

    <span class="row faint legend" aria-label="Issue status colours">
      {#each STATUSES as s (s)}
        <span class="lg"><span class="dot" style="--c:var(--{s})"></span>{statusName(s)}</span>
      {/each}
      <span class="lg">dashed = queued</span>
    </span>
  {#if launchDone}
    <p class="launch-done" role="status">
      {launchDone}
      <button class="btn ghost sm" onclick={() => (launchDone = null)}>Dismiss</button>
    </p>
  {/if}

  {#if showLaunchForm}
    <form class="launch-form" onsubmit={submitLaunch}>
      <div class="launch-form-head">
        <b>Launch a new agent</b>
        <span>Starts an OpenCode session on the chosen machine through its runner. The server never runs shell, and a failed launch stays on the new card with its reason.</span>
      </div>
      {#if launchMachines.length === 0}
        <p class="launch-note" role="status">
          No launch machines are configured on this server yet. Add a
          <code>[[launch.machines]]</code> entry with a runner URL and secret env var, then reopen this form.
        </p>
      {/if}
      <div class="launch-grid">
        <label>
          Agent name
          <input
            class="launch-input"
            bind:value={launchName}
            required
            maxlength="64"
            placeholder="curated name or your own"
            autocomplete="off"
          />
        </label>
        <label>
          Machine
          <select class="launch-input" bind:value={launchMachine} required disabled={launchMachines.length === 0}>
            {#each launchMachines as m (m.name)}
              <option value={m.name} disabled={!m.available}>{m.name}{m.available ? "" : " (unavailable)"}</option>
            {/each}
          </select>
        </label>
        <label>
          Area or repos
          <input class="launch-input" bind:value={launchArea} maxlength="256" placeholder="e.g. breadboard web" autocomplete="off" />
        </label>
        <label>
          Model
          <input class="launch-input" bind:value={launchModel} required maxlength="128" placeholder="model id" autocomplete="off" />
        </label>
        <label class="launch-wide">
          Opening prompt (optional)
          <textarea class="launch-input" bind:value={launchPrompt} maxlength="8000" rows="3" placeholder="First instruction the new session sees"></textarea>
        </label>
        <label class="launch-check">
          <input type="checkbox" bind:checked={launchPersistent} />
          Persistent agent (kept on the roster; never auto-pruned)
        </label>
        <label>
          Restart policy
          <select class="launch-input" bind:value={launchRestart} disabled={!launchPersistent}>
            <option value="off">off</option>
            <option value="always">always</option>
            <option value="on-failure">on-failure</option>
          </select>
        </label>
      </div>
      {#if nameSuggestions.length}
        <div class="launch-suggest">
          <span>Free curated names:</span>
          {#each nameSuggestions as suggestion (suggestion)}
            <button type="button" class="btn ghost sm" onclick={() => (launchName = suggestion)}>{suggestion}</button>
          {/each}
        </div>
      {/if}
      {#if launchError}
        <p class="launch-failed" role="alert">Launch failed: {launchError}</p>
      {/if}
      <div class="launch-actions">
        <button
          type="submit"
          class="btn sm"
          disabled={launchBusy || launchMachines.length === 0}
        >{launchBusy ? "Launching..." : "Launch agent"}</button>
        <button type="button" class="btn ghost sm" onclick={() => (showLaunchForm = false)}>Cancel</button>
      </div>
    </form>
  {/if}

  <!-- The drop target only makes sense while cards are on screen to drag;
       above an empty state it is one more zone saying nothing. -->
  {#if sections.length}
    <div
      class="root-drop"
      class:active={!!draggingId}
      class:over={rootDropOver}
      data-drop-root="true"
      role="button"
      tabindex="-1"
      aria-label="Drop here to make a card top level, or use the card menu's Clear orchestrator entry"
      ondragover={(e) => {
        e.preventDefault();
        rootDropOver = true;
        if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
      }}
      ondragleave={() => (rootDropOver = false)}
      ondrop={dropOnRoot}
    >
      <b>Top level</b>
      <span class="drop-hint">drop a card here to clear its orchestrator</span>
      <span class="touch-hint">no drag on touch: open a card's ⋮ menu and choose Clear orchestrator</span>
    </div>
  {/if}

  {#if !sections.length}
    <div class="empty">
      <svg viewBox="0 0 24 24" aria-hidden="true">
        <rect x="4" y="7" width="16" height="12" rx="3" fill="none" stroke="currentColor" stroke-width="1.4" />
        <path d="M12 3v4M8.5 12.5h.01M15.5 12.5h.01M9.5 16h5" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" />
      </svg>
      <p>
        {store.agentsError
          ? "The agent roster couldn't be loaded, so this is not a real empty fleet. Retry above."
          : focus
          ? `No agents are linked to ${focus}.`
          : hiddenCount > 0 && !showHidden
            ? `All ${hiddenCount} agent${hiddenCount === 1 ? " is" : "s are"} hidden. Use Show hidden to reveal them.`
            : staleOnly
              ? "No stale claims: every claim has a heartbeat inside the last 5 minutes."
              : staleToggleCount > 0 && !showStale
                ? `All ${staleToggleCount} agent${staleToggleCount === 1 ? " is" : "s are"} stale and hidden from the default view. Pinned stale cards stay visible. Use Show stale to inspect the rest.`
                : abandonedToggleCount > 0 && !showAbandoned
                  ? `All ${abandonedToggleCount} agent${abandonedToggleCount === 1 ? " is" : "s are"} abandoned and hidden from the default view. Pinned rows are never removed. Use Show abandoned to inspect them.`
                  : "No agent is working an issue right now."}
      </p>
      <p class="hint">
        Agents claim with <code>breadboard claim KEY --agent NAME</code> or the <code>claim_issue</code> MCP tool.
        Claims tint the card on the board until released.
      </p>
    </div>
  {:else}
    <div class="sections">
      {#each sections as section (section.key)}
        <section
          class="group"
          class:orch-section={section.kind === "orchestrator"}
          class:unlinked-section={section.kind === "unlinked"}
          data-section={section.key}
          data-kind={section.kind}
          data-orchestrator={section.root?.name ?? ""}
        >
          <header class="group-head">
            {#if section.kind === "orchestrator" && section.root}
              {@const root = section.root}
              <span class="tag role-badge orch">orchestrator</span>
              <b class="group-name" title={root.name}>{root.name}</b>
              {#if !section.rootRendered}<span class="tag hidden-badge">{root.hidden ? "hidden" : "stale"}</span>{/if}
              {#if root.paused}<span class="tag paused-badge" title="Claims kept; new claims blocked until resumed">paused</span>{/if}
              <span class="group-meta">
                {section.directTotal} subagent{section.directTotal === 1 ? "" : "s"} · {section.directLive} live
              </span>
              {#if root.treeLimit > 0}
                <span
                  class="budget tree"
                  class:warn={root.treeExclusive * 5 >= root.treeLimit * 4}
                  class:full={root.treeExclusive >= root.treeLimit}
                  title="Live exclusive claims across this orchestrator tree: {root.treeExclusive} of {root.treeLimit}"
                >tree {root.treeExclusive}/{root.treeLimit}</span>
              {/if}
              <span class="grow"></span>
              {#if !section.rootRendered && root.hidden}
                <button class="btn ghost sm" onclick={() => void unhideGroup(root)}>Unhide</button>
              {/if}
              <button class="btn ghost sm" onclick={() => focusOn(root.name)}>Focus</button>
            {:else if section.kind === "unlinked"}
              <span class="tag role-badge unlinked">unlinked</span>
              <b class="group-name">No registered parent</b>
              <code class="raw-parent" title="Parent session {section.rawParent}">{section.rawParent}</code>
              <span class="group-meta">
                {section.nodes.length} agent{section.nodes.length === 1 ? "" : "s"} · that session is not on the roster
              </span>
            {:else}
              <b class="group-name">Independent agents</b>
              <span class="group-meta">{section.nodes.length} with no parent session</span>
            {/if}
          </header>

          {#if section.kind === "orchestrator" && section.root}
            {@const root = section.root}
            {#if section.rootRendered}
              <div class="root-card">{@render agentCard(root)}</div>
            {/if}
            {#if section.nodes[0]?.children.length}
              <div class="inset root-inset">
                <div class="cardgrid">
                  {#each section.nodes[0].children as child (child.group.id)}
                    {@render subtree(child)}
                  {/each}
                </div>
              </div>
            {/if}
          {:else}
            <div class="cardgrid">
              {#each section.nodes as node (node.group.id)}
                {@render subtree(node)}
              {/each}
            </div>
          {/if}
        </section>
      {/each}
    </div>
  {/if}
</div>

{#if selected}
  <div class="scrim" role="presentation" transition:fade={{ duration: 120 }} onclick={(e) => e.target === e.currentTarget && closeAgent()}>
    <div
      class="modal"
      role="dialog"
      aria-modal="true"
      aria-label="Agent {selected.name}"
      tabindex="-1"
      bind:this={panelEl}
      style="--agent:{agentColor(selected.name)}"
      transition:fly={{ y: 8, duration: 160 }}
    >
      <header class="mhead">
        <span class="avatar big" aria-hidden="true">
          <svg viewBox="0 0 16 16"><rect x="3.2" y="5" width="9.6" height="7.4" rx="2" fill="none" stroke="currentColor" stroke-width="1.3" /><path d="M8 2.2v2.6M6.1 8.2h.01M9.9 8.2h.01M6.4 10.4h3.2" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" /></svg>
        </span>
        <div class="mid">
          <div class="mname">
            {selected.name}
            {#if selected.login != null && selected.login !== store.me?.login}<span class="alogin">{selected.login}</span>{/if}
            {#if selected.hidden}<span class="tag hidden-badge">hidden</span>{/if}
            {#if selected.pinned}<span class="tag pinned-badge">pinned</span>{/if}
            {#if selected.paused}<span class="tag paused-badge">paused</span>{/if}
          </div>
          {#if selected.message}<p class="mmessage">{selected.message}</p>{/if}
          <div class="msub">
            {selected.presence}
            {#if selected.hidden}· hidden{/if}
            {#if selected.work.length}· {selected.work.length} exclusive{/if}
            {#if selected.intents.length}· {selected.intents.length} queued{/if}
            {#if selected.stale}· <span class="bad">{selected.stale} stale claims</span>{/if}
            · {selected.lastSeen ? `last seen ${ago(selected.lastSeen, now)}` : "no session heartbeat"}
          </div>
        </div>
        <button class="close" aria-label="Close" onclick={closeAgent}>
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m4 4 8 8M12 4l-8 8" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" /></svg>
        </button>
        <div class="mhead-actions">
          {#if selected.work.length}
            <span class="completion big">
              <Ring done={selected.done} total={selected.work.length} color={agentColor(selected.name)} size={18} />
              <b>{selected.done}</b><span class="cslash">/</span>{selected.work.length} done
            </span>
          {/if}
          <button
            class="btn sm message-agent"
            title="Open the DM with {selected.name}"
            onclick={() => messageAgent(selected)}
          >Message</button>
          {#if selected.hidden}
            <button class="btn sm" onclick={() => void unhideGroup(selected)}>Unhide</button>
          {:else}
            <button class="btn sm" onclick={() => void hideGroup(selected)}>Hide</button>
          {/if}
          {#if selected.paused}
            <button class="btn sm" onclick={() => void resumeGroup(selected)}>Resume</button>
          {:else}
            <button class="btn sm" onclick={() => void pauseGroup(selected)}>Pause</button>
          {/if}
          {#if selected.pinned}
            <button class="btn sm" onclick={() => void unpinGroup(selected)}>Unpin</button>
          {:else}
            <button class="btn sm" onclick={() => void pinGroup(selected)}>Pin</button>
          {/if}
          <button class="btn sm danger" onclick={() => void killGroup(selected)}>Kill</button>
        </div>
      </header>

      <div class="session">
        <div class="srow chat-row" data-dm-agent={selected.name} data-dm-unread={selectedDmUnread}>
          <span class="slabel">chat</span>
          <a
            class="dm-link"
            href={selectedDmHref}
            title="Open the DM with {selected.name}"
            onclick={(e) => {
              e.preventDefault();
              messageAgent(selected);
            }}
          >{selectedDmHref}</a>
          <span
            class="dm-unread"
            class:on={selectedDmUnread > 0}
            title={selectedDmUnread
              ? `${selectedDmUnread} unread message${selectedDmUnread === 1 ? "" : "s"} from ${selected.name}`
              : "No unread messages"}
          >{selectedDmUnread ? `${selectedDmUnread} unread` : "no unread"}</span>
          <button class="btn ghost sm" onclick={() => void copyDmLink()}>
            {copied === selectedDmUrl ? "Copied" : "Copy link"}
          </button>
        </div>
        <div class="srow">
          <span class="slabel">session</span>
          {#if selected.sessionId}
            {#if selected.sessionTitle}
              <span class="stitle" title="Session title">{selected.sessionTitle}</span>
            {/if}
            <code class="sid" title="Select and copy">{selected.sessionId}</code>
            <button class="btn ghost sm" onclick={() => void copySession(selected.sessionId)}>
              {copied === selected.sessionId ? "Copied" : "Copy"}
            </button>
          {:else}
            <span class="muted">not captured yet</span>
          {/if}
        </div>
        <div class="srow">
          <span class="slabel">host</span><span>{selected.host ?? "unknown"}</span>
          <span class="slabel">pid</span><span>{selected.pid ?? "unknown"}</span>
          <span class="slabel">last seen</span>
          <span>{selected.lastSeen ? ago(selected.lastSeen, now) : "never"}</span>
        </div>
        {#if selected.orchestrator}
          <div class="srow">
            <span class="slabel">orchestrator</span>
            <button class="linklike" onclick={() => focusOn(selected.orchestrator)}>
              {selected.orchestrator}
            </button>
          </div>
        {:else if selected.parentAgentName}
          <div class="srow">
            <span class="slabel">parent agent</span>
            <code class="sid" title="Parent agent is not on the roster">{selected.parentAgentName}</code>
          </div>
        {:else if selected.parentSessionId}
          <div class="srow">
            <span class="slabel">parent session</span>
            <code class="sid" title="Parent session is not registered yet">{selected.parentSessionId}</code>
          </div>
        {/if}
        {#if selectedSubagents?.total}
          <div class="srow">
            <span class="slabel">subagents</span>
            <span>{selectedSubagents.live} live of {selectedSubagents.total}</span>
          </div>
        {/if}
        <div class="srow">
          <span class="slabel">claims</span>
          <span>{selected.work.length} of {selected.exclusiveLimit} exclusive</span>
          {#if selected.orchestrator || selectedSubagents?.total}
            <span class="slabel">tree</span>
            <span>{selected.treeExclusive} of {selected.treeLimit}</span>
          {/if}
        </div>
        {#if selected.hidden}
          <div class="hidden-note">
            Hidden{selected.hiddenBy ? ` by ${selected.hiddenBy}` : ""}{selected.hiddenAt ? ` ${ago(selected.hiddenAt, now)}` : ""}.
            Claims, chat identity and history are untouched.
          </div>
        {/if}
        {#if selected.paused}
          <div class="paused-note">
            Paused{selected.pausedBy ? ` by ${selected.pausedBy}` : ""}{selected.pausedAt ? ` ${ago(selected.pausedAt, now)}` : ""}.
            Claims are kept; new claims are blocked until resumed.
          </div>
        {/if}
        <div class="dispatch-panel">
          <span class="slabel">dispatch work</span>
          {#if selected.dispatches.length}
            <div class="dispatch-queue" aria-label="Dispatched work queue">
              {#each selected.dispatches as d (d.dispatch_id)}
                <button
                  type="button"
                  class="dq-chip"
                  title="{d.issue_key}: {d.issue_title}{d.note ? ` · ${d.note}` : ''}"
                  onclick={() => openIssue(d.issue_key)}
                >{d.issue_key}</button>
              {/each}
            </div>
          {/if}
          <form class="dispatch-form" onsubmit={submitPanelDispatch}>
            <input
              class="dispatch-input"
              bind:value={panelDispatchKey}
              required
              maxlength="32"
              placeholder="Issue key, e.g. BB-155"
              aria-label="Issue key to dispatch to {selected.name}"
            />
            <input
              class="dispatch-input"
              bind:value={panelDispatchNote}
              maxlength="2000"
              placeholder="Note (optional)"
              aria-label="Dispatch note to {selected.name}"
            />
            <button type="submit" class="btn ghost sm" disabled={panelDispatchBusy}>
              {panelDispatchBusy ? "Dispatching…" : "Dispatch"}
            </button>
          </form>
          {#if panelDispatchMsg}
            <p class="dispatch-msg" role="status">{panelDispatchMsg}</p>
          {/if}
          <p class="dispatch-hint">Only {selected.name} can claim a dispatched issue while it stands; they get a chat wake-up naming it.</p>
        </div>
        {#if selected.pinned}
          <div class="pinned-note">
            Pinned{selected.pinnedBy ? ` by ${selected.pinnedBy}` : ""}{selected.pinnedAt ? ` ${ago(selected.pinnedAt, now)}` : ""}.
            Automatic roster cleanup never removes this row. Unpin to let it age out; Kill still removes it now.
          </div>
        {/if}
      </div>

      <UsageStats agent={selected.name} settingsEnabled />

      <div class="mbody">
        {#if selected.claims.length}
          {#each selected.claims as c (c.id)}
            {@render claimRow(c)}
          {/each}
        {:else}
          <div class="no-claims">No claims. This is an idle session on the roster.</div>
        {/if}
        <ActivityPanel agent={selected.name} onOpenIssue={openIssue} onOpenChat={openActivityChat} />
      </div>
    </div>
  </div>
{/if}

<style>
  .wrap {
    height: 100%;
    overflow-y: auto;
    padding: 18px 20px 36px;
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  /* BB-209: the shared --ink-3 mix (62% ink-dim over bg) measures about 3.07:1
     on the card surfaces, and everything it colours here is functional small
     text: claim budgets, heartbeat age, legend swatches and stat labels. Lift
     the token for this page and the agent panel only, so the Chat and board
     pages keep their current look. 90% measures 5.7:1 on --surface and 4.8:1
     on the --raise hover surface, both above the 4.5:1 AA floor. */
  .wrap,
  .scrim {
    --ink-3: color-mix(in srgb, var(--ink-dim) 90%, var(--bg));
  }

  /* --- summary ------------------------------------------------------- */
  /* The roll-up sentence is the point of this card, so it gets a reserved
     column and is allowed to wrap. Before, `auto` gave the eleven stat tiles
     all the space at 1280 and the sentence was clipped to 14 characters in a
     107px box (BB-202). */
  .summary {
    display: grid;
    grid-template-columns: minmax(320px, 0.9fr) minmax(0, 1.6fr);
    gap: 20px;
    align-items: center;
    padding: 14px 16px;
    border: 1px solid var(--line);
    border-radius: 12px;
    background: linear-gradient(180deg, var(--surface), var(--sunk));
  }
  .progress {
    display: flex;
    flex-direction: column;
    gap: 7px;
    min-width: 0;
  }
  .ptop {
    display: flex;
    align-items: baseline;
    gap: 10px;
    flex-wrap: wrap;
  }
  .plabel {
    font: 650 15px/1 var(--font-display);
    letter-spacing: -0.01em;
    white-space: nowrap;
  }
  .plive {
    margin-left: auto;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font: 500 10px/1 var(--font-mono);
    color: var(--ok);
  }
  .plive i {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: currentColor;
    box-shadow: 0 0 0 3px color-mix(in srgb, var(--ok) 16%, transparent);
    animation: pulse 2.4s ease-in-out infinite;
  }
  .plive.off {
    color: var(--ink-3);
  }
  .plive.off i {
    animation: none;
    box-shadow: none;
  }
  /* BB-246: a failed roster must not look like a healthy empty fleet. */
  .roster-error {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0 0 10px;
    padding: 9px 12px;
    border: 1px solid color-mix(in oklab, var(--bad, #c0392b) 45%, transparent);
    border-radius: 8px;
    background: color-mix(in oklab, var(--bad, #c0392b) 10%, transparent);
    color: var(--ink);
    font-size: 12.5px;
  }
  .roster-error span {
    flex: 1;
    min-width: 0;
  }
  /* BB-156 launch form and card launch state. */
  .launch-failed {
    margin: 6px 0 0;
    padding: 7px 10px;
    border: 1px solid color-mix(in oklab, var(--bad, #c0392b) 45%, transparent);
    border-radius: 8px;
    background: color-mix(in oklab, var(--bad, #c0392b) 10%, transparent);
    color: var(--ink);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .launch-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
    margin: 6px 0 0;
  }
  .launch-chip {
    padding: 2px 7px;
    border: 1px solid var(--line);
    border-radius: 99px;
    background: var(--accent-soft);
    color: var(--ink-dim);
    font: 500 10.5px var(--font-mono);
    overflow-wrap: anywhere;
  }
  .launch-chip.persistent {
    border-color: color-mix(in oklab, var(--ok) 45%, var(--line));
    color: var(--ok);
  }
  .launch-done {
    display: flex;
    align-items: center;
    gap: 10px;
    margin: 0 0 10px;
    padding: 9px 12px;
    border: 1px solid color-mix(in oklab, var(--ok) 45%, transparent);
    border-radius: 8px;
    background: color-mix(in oklab, var(--ok) 10%, transparent);
    font-size: 12.5px;
  }
  .launch-form {
    margin: 0 0 12px;
    padding: 14px;
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--raise);
    box-shadow: var(--shadow-pop);
  }
  .launch-form-head {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 8px 12px;
    margin-bottom: 10px;
    font-size: 12.5px;
    color: var(--ink-dim);
  }
  .launch-form-head b {
    color: var(--ink);
    font-size: 13.5px;
  }
  .launch-note {
    margin: 0 0 10px;
    font-size: 12px;
    color: var(--ink-dim);
  }
  .launch-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(180px, 1fr));
    gap: 10px;
  }
  .launch-grid label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--ink-dim);
  }
  .launch-grid .launch-wide {
    grid-column: 1 / -1;
  }
  .launch-grid .launch-check {
    flex-direction: row;
    align-items: center;
    font-weight: 400;
  }
  .launch-input {
    padding: 7px 9px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--bg);
    color: var(--ink);
    font: 400 12.5px var(--font-ui);
  }
  .launch-input:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .launch-suggest {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    margin-top: 10px;
    font-size: 11.5px;
    color: var(--ink-dim);
  }
  .launch-form .launch-failed {
    margin-top: 10px;
  }
  .launch-actions {
    display: flex;
    gap: 8px;
    margin-top: 12px;
  }
  @keyframes pulse {
    50% { box-shadow: 0 0 0 5px transparent; }
  }
  .track {
    height: 6px;
    border-radius: 99px;
    background: color-mix(in srgb, var(--ink) 8%, transparent);
    overflow: hidden;
  }
  .fill {
    display: block;
    height: 100%;
    border-radius: 99px;
    background: linear-gradient(90deg, color-mix(in srgb, var(--ok) 75%, var(--accent)), var(--ok));
    transition: width 0.3s var(--ease);
  }
  .widget-line {
    font: 400 10.5px/1.4 var(--font-mono);
    color: var(--ink-3);
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .stats {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    min-width: 0;
  }
  .stat {
    min-width: 54px;
    padding: 7px 9px;
    border-radius: 8px;
    background: color-mix(in srgb, var(--ink) 4%, transparent);
    border: 1px solid var(--line);
    text-align: center;
  }
  .stat b {
    display: block;
    font: 650 17px/1 var(--font-display);
    font-variant-numeric: tabular-nums;
  }
  .stat span {
    display: block;
    margin-top: 4px;
    font: 500 9.5px/1 var(--font-mono);
    letter-spacing: 0.04em;
    color: var(--ink-3);
  }
  .stat.bad {
    border-color: color-mix(in srgb, var(--danger) 40%, transparent);
    background: color-mix(in srgb, var(--danger) 9%, transparent);
  }
  .stat.bad b {
    color: var(--danger);
  }
  .stat.live b {
    color: var(--ok);
  }
  .stat.warn {
    border-color: color-mix(in srgb, var(--status-review) 38%, transparent);
    background: color-mix(in srgb, var(--status-review) 8%, transparent);
  }
  .stat.warn b {
    color: var(--status-review);
  }
  .drag-reason {
    margin: 0;
    padding: 7px 10px;
    border-radius: 8px;
    border: 1px solid color-mix(in srgb, var(--danger) 45%, transparent);
    background: color-mix(in srgb, var(--danger) 10%, transparent);
    color: var(--danger);
    font: 500 11.5px/1.35 var(--font-mono);
  }
  /* --- bar ----------------------------------------------------------- */
  .bar {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }
  .seg {
    display: inline-flex;
    padding: 2px;
    border-radius: 8px;
    background: var(--sunk);
    border: 1px solid var(--line);
  }
  .seg button {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 0;
    background: none;
    padding: 5px 10px;
    border-radius: 6px;
    font-size: 12px;
    font-weight: 500;
    color: var(--ink-3);
  }
  .seg button.on {
    background: var(--raise);
    color: var(--ink);
  }
  .seg span {
    font: 500 10px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .seg span.bad {
    color: var(--danger);
  }
  .hidden-toggle {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--sunk);
    padding: 5px 10px;
    font: 500 12px/1 var(--font-ui);
    color: var(--ink-3);
    cursor: pointer;
  }
  .hidden-toggle.on {
    background: color-mix(in srgb, var(--status-review) 14%, var(--raise));
    border-color: color-mix(in srgb, var(--status-review) 45%, var(--line));
    color: var(--ink);
  }
  .abandoned-toggle.on {
    background: color-mix(in srgb, var(--danger) 12%, var(--raise));
    border-color: color-mix(in srgb, var(--danger) 40%, var(--line));
  }
  .stale-toggle.on {
    background: color-mix(in srgb, var(--status-review) 12%, var(--raise));
    border-color: color-mix(in srgb, var(--status-review) 40%, var(--line));
  }
  .hidden-toggle span {
    font: 500 10px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .focus-banner {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    padding: 4px 6px 4px 10px;
    border-radius: 8px;
    border: 1px solid color-mix(in srgb, var(--accent) 35%, var(--line));
    background: color-mix(in srgb, var(--accent) 9%, transparent);
    font: 400 11px/1.3 var(--font-ui);
    color: var(--ink-dim);
  }
  .focus-banner b {
    color: var(--ink);
    font-weight: 650;
  }
  .focus-banner .btn {
    height: 22px;
  }
  .legend {
    display: flex;
    align-items: center;
    gap: 9px;
    flex-wrap: wrap;
    font: 400 10px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .lg {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .dot {
    width: 9px;
    height: 9px;
    border-radius: 3px;
    display: inline-block;
  }
  .intent-dot {
    background: transparent;
    border: 1px dashed var(--ink-3);
  }
  .live-note {
    font: 400 10.5px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .grow {
    flex: 1;
  }
  .btn.sm {
    height: 26px;
    padding: 0 9px;
    font-size: 11.5px;
  }

  /* --- hierarchy sections ---------------------------------------------- */
  /* Sections stack in roster order; masonry only applies inside one section,
     so a heartbeat cannot reshuffle the tree. */
  .sections {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
  .group {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
    padding: 10px 12px 12px;
    border: 1px solid var(--line);
    border-radius: 14px;
    background: color-mix(in srgb, var(--surface) 55%, var(--sunk));
  }
  .group.orch-section {
    border-color: color-mix(in srgb, var(--accent) 26%, var(--line));
    background: linear-gradient(
      180deg,
      color-mix(in srgb, var(--accent) 5%, var(--surface)),
      var(--surface) 180px
    );
  }
  .group.unlinked-section {
    border-style: dashed;
  }
  .group-head {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
  }
  .group-name {
    max-width: 46ch;
    font: 650 13px/1.2 var(--font-display);
    color: var(--ink);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .group-meta {
    font: 400 10px/1.4 var(--font-mono);
    color: var(--ink-3);
  }
  .group-head .budget {
    padding: 2px 6px;
    font: 500 10px/1.15 var(--font-mono);
  }
  .raw-parent {
    max-width: 100%;
    padding: 2px 6px;
    border: 1px solid var(--line);
    border-radius: 5px;
    background: var(--raise);
    font: 400 10px/1.45 var(--font-mono);
    color: var(--ink-dim);
    overflow-wrap: anywhere;
    word-break: break-all;
  }
  /* Row-wise grid, not CSS columns: cards flow left to right, top to
     bottom in roster order, so the busiest-first sort is the order the eye
     reads and a height change never rebalances a card into another column. */
  .cardgrid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(240px, 100%), 1fr));
    column-gap: 10px;
    align-items: start;
  }
  .node {
    break-inside: avoid;
  }
  .root-card {
    break-inside: avoid;
  }
  /* The connector line is the relationship: children read as nested under the
     card above instead of as unrelated cards with a truncated chip. */
  .inset {
    margin-left: 10px;
    padding-left: 12px;
    border-left: 2px solid color-mix(in srgb, var(--accent) 30%, var(--line));
  }
  .root-inset {
    margin-left: 14px;
  }
  .hidden-group {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
    padding: 9px 11px;
    border: 1px dashed color-mix(in srgb, var(--status-review) 45%, var(--line));
    border-radius: 10px;
    background: color-mix(in srgb, var(--status-review) 4%, var(--surface));
  }
  .overflow-note {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    margin: 0 0 10px;
    padding: 7px 10px;
    border: 1px dashed var(--line-2);
    border-radius: 8px;
    font: 400 10.5px/1.4 var(--font-mono);
    color: var(--ink-3);
  }
  .overflow-note b {
    color: var(--ink-dim);
    font-weight: 600;
  }
  .role-badge {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    font: 700 8.5px/1 var(--font-mono);
    letter-spacing: 0.06em;
    text-transform: uppercase;
    padding: 3px 6px;
    border-radius: 4px;
  }
  .role-badge.orch {
    color: var(--accent);
    background: color-mix(in srgb, var(--accent) 12%, transparent);
    border: 1px solid color-mix(in srgb, var(--accent) 35%, transparent);
  }
  .role-badge.sub {
    color: var(--ink-3);
    background: color-mix(in srgb, var(--ink) 6%, transparent);
  }
  .role-badge.unlinked {
    color: var(--status-review);
    background: color-mix(in srgb, var(--status-review) 11%, transparent);
  }
  .agent-card {
    display: flex;
    flex-direction: column;
    gap: 10px;
    width: 100%;
    margin: 0 0 10px;
    padding: 11px 12px 9px;
    border-radius: 12px;
    border: 1px solid var(--line);
    background: var(--surface);
    text-align: left;
    cursor: pointer;
    break-inside: avoid;
    font: inherit;
    color: inherit;
    position: relative;
    transition: border-color 0.15s, background-color 0.15s, transform 0.15s;
  }
  .agent-card.dragging {
    opacity: 0.55;
  }
  .agent-card.drop-target {
    border-color: var(--agent);
    box-shadow: 0 0 0 2px color-mix(in srgb, var(--agent) 45%, transparent);
    background: color-mix(in srgb, var(--agent) 9%, var(--surface));
  }
  .agent-card:focus-visible {
    outline: 2px solid color-mix(in srgb, var(--agent) 70%, var(--ink));
    outline-offset: 2px;
  }
  .agent-card:hover {
    background: var(--raise);
    border-color: color-mix(in srgb, var(--agent) 45%, var(--line));
    transform: translateY(-1px);
  }
  .agent-card.stale {
    border-color: color-mix(in srgb, var(--danger) 32%, var(--line));
  }
  .agent-card.paused {
    border-color: color-mix(in srgb, var(--status-doing) 55%, var(--line));
    background: color-mix(in srgb, var(--status-doing) 5%, var(--surface));
  }
  .agent-card.pinned {
    border-color: color-mix(in srgb, var(--accent) 45%, var(--line));
  }
  .pin-card.on {
    color: var(--accent);
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
    background: var(--accent-soft);
  }
  .agent-card.hidden {
    border-style: dashed;
    border-color: color-mix(in srgb, var(--status-review) 45%, var(--line));
    background: color-mix(in srgb, var(--status-review) 3%, var(--surface));
  }
  .agent-card.orchestrator {
    border-left: 3px solid var(--agent);
    background: color-mix(in srgb, var(--agent) 5%, var(--surface));
  }
  .agent-card.subagent-card {
    background: color-mix(in srgb, var(--sunk) 45%, var(--surface));
  }
  .acheck {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .avatar {
    display: grid;
    place-items: center;
    width: 26px;
    height: 26px;
    flex: none;
    border-radius: 8px;
    color: var(--agent);
    background: color-mix(in srgb, var(--agent) 13%, transparent);
    border: 1px solid color-mix(in srgb, var(--agent) 30%, transparent);
  }
  .avatar svg {
    width: 15px;
    height: 15px;
  }
  .avatar.big {
    width: 32px;
    height: 32px;
    border-radius: 9px;
  }
  .avatar.big svg {
    width: 18px;
    height: 18px;
  }
  .aid {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .aid .role-badge {
    align-self: flex-start;
  }
  .aname {
    font-size: 13px;
    font-weight: 650;
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .alogin {
    font: 400 9.5px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .amessage {
    font-size: 11px;
    line-height: 1.35;
    color: var(--ink-dim);
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .asession {
    font: 400 10.5px/1.35 var(--font-ui);
    color: var(--ink-dim);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .rel-raw {
    display: block;
    align-self: stretch;
    font: 400 9.5px/1.5 var(--font-mono);
    color: var(--ink-3);
    overflow-wrap: anywhere;
    word-break: break-all;
  }
  .rel-raw code {
    font: inherit;
    color: var(--ink-dim);
  }
  .mmessage {
    margin: 3px 0 0;
    font-size: 12px;
    line-height: 1.45;
    color: var(--ink-dim);
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .badges {
    margin-left: auto;
    display: inline-flex;
    align-items: center;
    justify-content: flex-end;
    gap: 4px;
    flex-wrap: wrap;
    flex: none;
    max-width: 64%;
  }
  .stale-badge,
  .hidden-badge,
  .paused-badge,
  .pinned-badge,
  .idle-badge,
  .queued-badge {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    font: 600 9px/1 var(--font-mono);
    text-transform: uppercase;
    letter-spacing: 0.04em;
    padding: 3px 6px;
    border-radius: 4px;
  }
  .stale-badge {
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 11%, transparent);
  }
  .paused-badge {
    color: var(--status-doing);
    background: color-mix(in srgb, var(--status-doing) 16%, transparent);
    border: 1px solid color-mix(in srgb, var(--status-doing) 40%, transparent);
  }
  .hidden-badge {
    color: var(--status-review);
    background: color-mix(in srgb, var(--status-review) 12%, transparent);
    border: 1px solid color-mix(in srgb, var(--status-review) 35%, transparent);
  }
  .pinned-badge {
    color: var(--accent);
    background: var(--accent-soft);
    border: 1px solid color-mix(in srgb, var(--accent) 40%, transparent);
  }
  .subagent-badge {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    font: 600 9px/1 var(--font-mono);
    text-transform: uppercase;
    letter-spacing: 0.04em;
    padding: 3px 6px;
    border-radius: 4px;
    color: var(--ok);
    background: color-mix(in srgb, var(--ok) 10%, transparent);
    border: 1px solid color-mix(in srgb, var(--ok) 30%, transparent);
  }
  .idle-badge {
    color: var(--ink-3);
    background: color-mix(in srgb, var(--ink) 7%, transparent);
  }
  .queued-badge {
    color: var(--status-review);
    background: color-mix(in srgb, var(--status-review) 12%, transparent);
  }
  .tiles {
    display: flex;
    flex-wrap: wrap;
    gap: 5px;
    break-inside: avoid;
  }
  .idle-line {
    display: flex;
    align-items: center;
    gap: 6px;
    min-height: 32px;
    font: 400 10.5px/1.4 var(--font-mono);
    color: var(--ink-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .idle-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex: none;
    background: var(--ink-3);
  }
  .idle-dot.live {
    background: var(--ok);
    box-shadow: 0 0 0 3px color-mix(in srgb, var(--ok) 15%, transparent);
  }
  .tile {
    width: 32px;
    height: 32px;
    border-radius: 9px;
    display: grid;
    place-items: center;
    font: 600 10px/1 var(--font-mono);
    color: #15110c;
    background: var(--status-backlog);
    transition: transform 0.12s var(--ease);
  }
  .agent-card:hover .tile {
    transform: scale(1.04);
  }
  .t-backlog { background: var(--status-backlog); }
  .t-todo { background: var(--status-todo); }
  .t-doing { background: var(--status-doing); }
  .t-review { background: var(--status-review); }
  .t-done { background: var(--status-done); }
  .tile.intent {
    background: transparent;
    border: 1.5px dashed color-mix(in srgb, var(--status-review) 75%, transparent);
    color: var(--ink-dim);
  }
  .tile.stale {
    box-shadow: 0 0 0 2px color-mix(in srgb, var(--danger) 65%, transparent);
  }

  /* BB-198: the footer is a wrapping row. Nothing shrinks below its own text
     and the menu keeps `margin-left: auto`, so a dense card puts a second
     footer line on the card instead of pushing the ⋮ button past the edge. */
  .afoot {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px 7px;
    padding-top: 2px;
    font: 400 10px/1.2 var(--font-mono);
    color: var(--ink-3);
  }
  .afoot > * {
    flex: none;
    white-space: nowrap;
  }
  .counts {
    color: var(--ink-3);
  }
  .budget {
    padding: 1px 5px;
    border-radius: 999px;
    border: 1px solid color-mix(in srgb, var(--ink-3) 35%, transparent);
    font-variant-numeric: tabular-nums;
    color: var(--ink-3);
  }
  .budget.tree {
    border-style: dashed;
  }
  .budget.warn {
    border-color: color-mix(in srgb, #d69e2e 70%, transparent);
    color: #d69e2e;
  }
  .budget.full {
    border-color: color-mix(in srgb, var(--danger) 70%, transparent);
    background: color-mix(in srgb, var(--danger) 12%, transparent);
    color: var(--danger);
  }
  .completion {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font: 500 10.5px/1 var(--font-mono);
    color: var(--ink-dim);
    font-variant-numeric: tabular-nums;
  }
  .completion b {
    color: var(--ink);
    font-weight: 600;
  }
  .completion .cslash {
    color: var(--ink-3);
  }
  .completion.big {
    font-size: 11.5px;
    margin-right: 8px;
  }
  .completion.muted {
    color: var(--ink-3);
    font-style: italic;
  }
  .gtick {
    color: var(--ink-3);
  }
  .card-menu-wrap {
    margin-left: auto;
  }

  /* --- modal ---------------------------------------------------------- */
  .scrim {
    position: fixed;
    inset: 0;
    z-index: 55;
    display: grid;
    place-items: center;
    padding: 24px;
    background: rgba(0, 0, 0, 0.55);
    backdrop-filter: blur(2px);
  }
  .modal {
    width: min(820px, 100%);
    max-height: min(80vh, 760px);
    display: flex;
    flex-direction: column;
    border-radius: 14px;
    border: 1px solid var(--line-2);
    background: var(--surface);
    box-shadow: var(--shadow-pop);
    outline: none;
    overflow: hidden;
  }
  .mhead {
    display: flex;
    align-items: flex-start;
    flex-wrap: wrap;
    gap: 10px;
    padding: 12px 14px;
    border-bottom: 1px solid var(--line);
    background: linear-gradient(90deg, color-mix(in srgb, var(--agent) 9%, transparent), transparent 55%);
  }
  .mid {
    flex: 1 1 220px;
    min-width: 0;
  }
  .mhead-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    flex-wrap: wrap;
    gap: 6px;
    margin-left: auto;
  }
  .mname {
    display: flex;
    align-items: baseline;
    flex-wrap: wrap;
    gap: 8px;
    font: 650 16px/1.2 var(--font-display);
    overflow-wrap: anywhere;
  }
  .msub {
    margin-top: 3px;
    font: 400 10.5px/1.3 var(--font-mono);
    color: var(--ink-3);
    overflow-wrap: anywhere;
  }
  .msub .bad {
    color: var(--danger);
  }
  .close {
    margin-left: 4px;
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    flex: none;
    border: 0;
    border-radius: 7px;
    background: none;
    color: var(--ink-3);
  }
  .close:hover {
    background: color-mix(in srgb, var(--ink) 7%, transparent);
    color: var(--ink);
  }
  .close svg {
    width: 14px;
    height: 14px;
  }
  .session {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 9px 14px;
    border-bottom: 1px solid var(--line);
    background: color-mix(in srgb, var(--ink) 2.5%, transparent);
    font: 400 10.5px/1.55 var(--font-mono);
    color: var(--ink-dim);
  }
  .srow {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .slabel {
    font: 600 9px/1 var(--font-mono);
    letter-spacing: 0.05em;
    text-transform: uppercase;
    color: var(--ink-3);
  }
  .sid {
    padding: 2px 6px;
    border-radius: 4px;
    background: var(--raise);
    border: 1px solid var(--line);
    color: var(--ink);
    user-select: all;
    overflow-wrap: anywhere;
  }
  .stitle {
    font: 400 11px/1.35 var(--font-ui);
    color: var(--ink-dim);
    overflow-wrap: anywhere;
  }
  .muted {
    color: var(--ink-3);
  }
  .linklike {
    border: 0;
    background: none;
    padding: 0;
    font: inherit;
    color: var(--accent);
    cursor: pointer;
  }
  .linklike:hover {
    text-decoration: underline;
  }
  .dm-link {
    color: var(--accent);
    text-decoration: none;
    overflow-wrap: anywhere;
  }
  .dm-link:hover {
    text-decoration: underline;
  }
  .dm-unread {
    padding: 1px 6px;
    border-radius: 99px;
    border: 1px solid var(--line-2);
    color: var(--ink-3);
    font: 500 9.5px/1.5 var(--font-mono);
  }
  .dm-unread.on {
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
    background: var(--accent-soft);
    color: var(--accent);
  }
  .paused-note {
    color: var(--status-doing);
    font-size: 11px;
  }
  .hidden-note {
    color: var(--status-review);
    font-size: 11px;
  }
  .pinned-note {
    color: var(--accent);
    font-size: 11px;
  }
  /* BB-155 dispatch queue chips and the panel dispatch form. */
  .dispatch-queue {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    margin-top: 7px;
  }
  .dq-label {
    font: 500 9.5px var(--font-mono);
    letter-spacing: 0.1em;
    text-transform: uppercase;
    color: var(--ink-3);
  }
  .dq-chip {
    padding: 2px 8px;
    border: 1px solid color-mix(in srgb, var(--accent) 45%, var(--line));
    border-radius: 99px;
    background: var(--accent-soft);
    color: var(--accent);
    font: 600 10.5px var(--font-mono);
    cursor: pointer;
  }
  .dq-chip:hover {
    border-color: var(--accent);
  }
  .dq-chip:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .dispatch-panel {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--line);
  }
  .dispatch-panel .dispatch-queue {
    margin-top: 0;
  }
  .dispatch-form {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    align-items: center;
  }
  .dispatch-input {
    padding: 6px 8px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--bg);
    color: var(--ink);
    font: 400 12px var(--font-ui);
    min-width: 0;
  }
  .dispatch-input:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 1px;
  }
  .dispatch-msg {
    margin: 0;
    font-size: 11.5px;
    color: var(--ink-dim);
    overflow-wrap: anywhere;
  }
  .dispatch-hint {
    margin: 0;
    font-size: 11px;
    color: var(--ink-3);
  }
  .no-claims {
    padding: 22px 16px;
    text-align: center;
    font-size: 12.5px;
    color: var(--ink-3);
  }
  .mbody {
    overflow-y: auto;
    display: flex;
    flex-direction: column;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 9px;
    padding: 8px 14px;
    min-width: 0;
    border-top: 1px solid color-mix(in srgb, var(--ink) 5%, transparent);
  }
  .row:first-child {
    border-top: 0;
  }
  .row:hover {
    background: color-mix(in srgb, var(--ink) 3%, transparent);
  }
  .row.intent {
    background: color-mix(in srgb, var(--surface) 92%, var(--bg));
  }
  .key {
    border: 0;
    background: none;
    padding: 0;
    flex: none;
    font: 600 10.5px/1 var(--font-mono);
    color: var(--accent);
    cursor: pointer;
  }
  .key:hover {
    text-decoration: underline;
  }
  .title {
    flex: 1;
    min-width: 0;
    font-size: 12.5px;
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .state {
    flex: none;
    font: 600 9px/1 var(--font-mono);
    letter-spacing: 0.04em;
    text-transform: uppercase;
    padding: 3px 6px;
    border-radius: 4px;
  }
  .state.idle { color: var(--ink-dim); background: color-mix(in srgb, var(--ink) 7%, transparent); }
  .state.warn { color: var(--status-review); background: color-mix(in srgb, var(--status-review) 13%, transparent); }
  .state.ok { color: var(--ok); background: color-mix(in srgb, var(--ok) 13%, transparent); }
  .state.bad { color: var(--danger); background: color-mix(in srgb, var(--danger) 11%, transparent); }
  .queued-pill {
    flex: none;
    font: 600 9px/1 var(--font-mono);
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--status-review);
    background: color-mix(in srgb, var(--status-review) 13%, transparent);
    padding: 3px 6px;
    border-radius: 4px;
  }
  .stale-pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    font: 600 9px/1 var(--font-mono);
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 11%, transparent);
    padding: 3px 6px;
    border-radius: 4px;
  }
  .chip-pr,
  .chip-branch {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex: none;
    max-width: 200px;
    padding: 2px 7px;
    border-radius: 5px;
    font: 400 10px/1.5 var(--font-mono);
    color: var(--ink-3);
    background: color-mix(in srgb, var(--ink) 4%, transparent);
    border: 1px solid var(--line);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .chip-pr {
    color: var(--status-review);
    text-decoration: none;
  }
  .chip-pr:hover {
    border-color: color-mix(in srgb, var(--status-review) 45%, transparent);
  }
  .chip-pr svg,
  .chip-branch svg {
    width: 10px;
    height: 10px;
    flex: none;
  }
  .hb {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    flex: none;
    font: 400 10px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .hb.stale {
    color: var(--danger);
  }
  .hb svg,
  .clock {
    width: 10px;
    height: 10px;
    flex: none;
  }
  .acts {
    display: flex;
    gap: 5px;
    flex: none;
  }

  /* --- empty --------------------------------------------------------- */
  .empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 8px;
    padding: 44px 20px;
    border: 1px dashed var(--line-2);
    border-radius: 12px;
    text-align: center;
  }
  .empty svg {
    width: 30px;
    height: 30px;
    color: var(--ink-3);
  }
  .empty p {
    margin: 0;
    font-size: 13px;
    color: var(--ink-dim);
  }
  .empty .hint {
    max-width: 52ch;
    font-size: 12px;
    color: var(--ink-3);
    line-height: 1.6;
  }
  .empty code {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--ink-dim);
    background: var(--raise);
    padding: 1px 5px;
    border-radius: 4px;
  }

  @media (max-width: 900px) {
    .summary {
      grid-template-columns: minmax(0, 1fr);
    }
    .stats {
      flex-wrap: wrap;
    }
    .legend {
      order: 3;
    }
    .scrim {
      padding: 10px;
    }
    .row {
      flex-wrap: wrap;
    }
    .title {
      flex-basis: 100%;
      order: 2;
    }
    .group-name {
      max-width: 100%;
      white-space: normal;
    }
    .inset {
      margin-left: 4px;
      padding-left: 9px;
    }
  }

  @media (max-width: 640px) {
    .wrap {
      padding: 12px 12px 30px;
    }
    .group {
      padding: 9px 9px 10px;
    }
    .root-inset {
      margin-left: 6px;
    }
    .badges {
      max-width: 100%;
    }
  }

  /* --- manual orchestrator edits ------------------------------------- */
  .root-drop {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 12px 16px;
    border: 1px dashed color-mix(in srgb, var(--agent, var(--ink-3)) 60%, var(--line));
    border-radius: 12px;
    background: color-mix(in srgb, var(--surface) 70%, var(--sunk));
    color: var(--ink-2);
    font: 500 12px/1.4 var(--font-body);
  }
  /* BB-211: a drag that starts several screens down needs a target it can
     actually see. While a drag is live the zone pins to the top of the
     scroller and paints an opaque background over the cards beneath it. */
  .root-drop.active {
    position: sticky;
    top: 0;
    z-index: 6;
    background: color-mix(in srgb, var(--surface) 88%, var(--sunk));
    box-shadow: 0 10px 24px rgba(0, 0, 0, 0.28);
  }
  .root-drop b {
    font: 650 13px/1.3 var(--font-display);
    color: var(--ink);
  }
  .root-drop.over {
    border-color: var(--ok);
    background: color-mix(in srgb, var(--ok) 10%, var(--surface));
    color: var(--ink);
  }
  .touch-hint {
    display: none;
  }
  @media (hover: none), (pointer: coarse) {
    .drop-hint {
      display: none;
    }
    .touch-hint {
      display: block;
    }
  }
  .card-menu-wrap {
    position: relative;
    display: inline-flex;
    flex: none;
  }
  .card-menu-btn {
    min-width: 24px;
    padding-inline: 6px;
  }
  .card-menu {
    position: absolute;
    right: 0;
    bottom: calc(100% + 6px);
    z-index: 20;
    display: flex;
    flex-direction: column;
    gap: 7px;
    width: 224px;
    padding: 10px;
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--raise, var(--surface));
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.18);
    cursor: default;
  }
  .menu-label {
    font: 600 11px/1.2 var(--font-body);
    color: var(--ink-2);
  }
  .menu-current {
    margin: 0;
    font: 400 10.5px/1.3 var(--font-mono);
    color: var(--ink-3);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .menu-filter {
    width: 100%;
    padding: 5px 6px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--surface);
    color: var(--ink);
    font: inherit;
  }
  .menu-select {
    width: 100%;
    padding: 5px 6px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--surface);
    color: var(--ink);
    font: inherit;
  }
  .menu-actions {
    display: flex;
    gap: 6px;
    justify-content: flex-end;
  }
  .menu-clear {
    justify-content: center;
    border-top: 1px solid var(--line);
    padding-top: 7px;
    margin-top: 1px;
    height: auto;
    padding-block: 7px;
  }

  /* Sit on top of the roster styles above so the mockup look wins. */
  .wrap { height: auto; overflow: visible; }
  .stats.mini { gap: 0; }
  .progress { flex-direction: row; gap: 0; }
  .toolbar button.on { color: var(--accent); }
  .tag { border: 0; text-transform: none; letter-spacing: 0; font: 500 11.5px/1 var(--font); }
  .role-badge.orch, .role-badge.sub, .role-badge.unlinked { background: #d8cfc021; color: var(--dim); }
  .aid { flex-direction: row; align-items: center; flex-wrap: wrap; gap: 8px; }

  .tile { width: auto; min-width: 0; height: auto; padding: 4px 8px; white-space: nowrap; }
</style>
