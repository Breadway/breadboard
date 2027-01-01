<script lang="ts">
  import { onMount, tick } from "svelte";
  import { api, errMsg, store } from "./store.svelte";
  import type { ChatMention, ChatMessage, ChatRoom, ChatUpload } from "@breadboard/api-client";
  import { splitFencedCode } from "./markdown";
  import { agentColor } from "./ui/colors";

  let rooms = $state<ChatRoom[]>([]);
  let selectedId = $state<number | null>(null);
  let messages = $state<ChatMessage[]>([]);
  let draft = $state("");
  let sending = $state(false);
  let deleting = $state<number | null>(null);
  let compacting = $state(false);
  let deletingRoom = $state<number | null>(null);
  let mentions = $state<ChatMention[]>([]);
  let mentionsLoading = $state(false);
  // Who can be mentioned in one room. A project channel only lists its people.
  let roomMentions = $state<{ room: number; list: ChatMention[] } | null>(null);
  let inputEl: HTMLTextAreaElement | undefined = $state();
  let mentionState = $state<{ start: number; query: string } | null>(null);
  let mentionIndex = $state(0);
  let pending = $state<ChatUpload[]>([]);
  let uploading = $state(false);
  let fileEl: HTMLInputElement | undefined = $state();
  let newRoom = $state(false);
  let roomName = $state("");
  let roomDesc = $state("");
  let mergeOpen = $state(false);
  let mergeName = $state("");
  let mergeSources = $state<number[]>([]);
  let merging = $state(false);
  let dmPicker = $state(false);
  let dmTarget = $state("");
  let scroller: HTMLDivElement | undefined = $state();
  let subs = $state<number[]>([]);
  let narrow = $state(false);
  let roomsOpen = $state(true);
  let reloadTimer: ReturnType<typeof setTimeout> | undefined;
  // An explicit pick (a DM deep link or a room click) must survive a room-list
  // fetch that started before the room existed. Plain, not reactive.
  let pendingPick: number | null = null;
  let pendingPickAt = 0;
  // Room-list responses are applied latest-request-wins. A GET captured before
  // a DM was created can resolve after the pick's own fetch; its sequence is
  // older, so it must not replace `rooms` and reset the header to the lobby.
  let roomRequestSeq = 0;
  let appliedRoomSeq = 0;
  // Plain (not reactive) on purpose: flipping it must not retrigger the
  // bottom-scroll effect. A deep link sets it while it waits for the target
  // room's messages to load and scroll into view.
  let suppressBottom = false;

  const selected = $derived(rooms.find((r) => r.id === selectedId));
  const shared = $derived(
    rooms
      .filter((r) => r.kind === "room")
      .sort((a, b) => (a.name === "lobby" ? -1 : b.name === "lobby" ? 1 : (a.name ?? "").localeCompare(b.name ?? ""))),
  );
  const mergeCandidates = $derived(
    shared.filter((r) => r.id !== selectedId && (r.project_id != null || (r.project_ids?.length ?? 0) > 0)),
  );
  const dms = $derived(
    rooms
      .filter((r) => r.kind === "dm")
      .sort((a, b) => (b.last_message?.created_at ?? "").localeCompare(a.last_message?.created_at ?? "")),
  );
  const knownAgents = $derived([...new Set(store.agents.map((a) => a.agent_name))].sort());
  const dmTargets = $derived.by(() => {
    const humans = mentions
      .filter((m) => m.kind === "human" && m.name !== store.me?.login)
      .map((m) => ({ value: m.name, label: m.name, kind: "human" }));
    const agents = knownAgents.map((name) => ({ value: name, label: name, kind: "agent" }));
    return [...humans, ...agents];
  });
  function mentionSlug(value: string): string {
    return value.replace(/\s+/g, "-").toLowerCase();
  }

  /** How well a slug matches the typed query: a prefix match first, then a
   *  match at a hyphen segment boundary (so "@scribe" finds
   *  "sourdough-scribe"), then any substring. Null means no match. */
  function mentionMatchTier(slug: string, query: string): number | null {
    if (!query || slug.startsWith(query)) return 0;
    if (slug.split("-").some((segment) => segment.startsWith(query))) return 1;
    if (slug.includes(query)) return 2;
    return null;
  }

  /** Ranked mention candidates (BB-207). Ranking signals, strongest first:
   *  who has actually spoken in this room most recently, who was mentioned
   *  here recently, then roster involvement (live, holding claims, acting
   *  as an orchestrator). Paused, hidden and abandoned rows sink. Shorter
   *  slugs win ties, which is what puts an orchestrator ahead of its
   *  numbered children instead of after the first ten of them. */
  const mentionMatches = $derived.by((): ChatMention[] => {
    const current = mentionState;
    if (!current || !selected) return [];
    const list: ChatMention[] = [];
    if (selected.kind === "room") {
      list.push({ name: "everyone", slug: "everyone", kind: "room" });
    }
    list.push(...(roomMentions?.room === selected.id ? roomMentions.list : []));

    const latestAuthorAt = new Map<string, number>();
    const latestMentionAt = new Map<string, number>();
    messages.forEach((message, index) => {
      latestAuthorAt.set(mentionSlug(memberDisplay(message.author_member)), index);
      for (const match of message.body.matchAll(/@([A-Za-z0-9_-]+)/g)) {
        latestMentionAt.set(match[1].toLowerCase(), index);
      }
    });
    const rosterBySlug = new Map(store.roster.map((entry) => [mentionSlug(entry.agent_name), entry]));
    const orchestrators = new Set<string>();
    for (const entry of store.roster) {
      const parent = entry.orchestrator ?? entry.parent_agent_name;
      if (parent) orchestrators.add(mentionSlug(parent));
    }
    const recency = (at: number | undefined, weight: number) =>
      at === undefined || messages.length === 0 ? 0 : ((at + 1) / messages.length) * weight;

    return list
      .map((item) => {
        // Usernames keep their capitals; the query and lookup keys are lowercase.
        const slug = item.slug.toLowerCase();
        const tier = mentionMatchTier(slug, current.query);
        if (tier === null) return null;
        let score = recency(latestAuthorAt.get(slug), 100) + recency(latestMentionAt.get(slug), 60);
        const roster = rosterBySlug.get(slug);
        if (roster) {
          if (roster.live) score += 15;
          if (roster.exclusive_count > 0) score += 10 + Math.min(roster.exclusive_count, 10);
          if (orchestrators.has(slug)) score += 20;
          if (roster.paused) score -= 15;
          if (roster.hidden) score -= 10;
          if (roster.abandoned) score -= 10;
        }
        // "@everyone" stays pinned to the top for prefix queries in a room.
        if (item.kind === "room" && tier === 0) score += 1000;
        return { item, tier, score };
      })
      .filter((ranked) => ranked !== null)
      .sort(
        (a, b) =>
          a.tier - b.tier ||
          b.score - a.score ||
          a.item.slug.length - b.item.slug.length ||
          a.item.slug.localeCompare(b.item.slug),
      )
      .map((ranked) => ranked.item);
  });
  const mentionItems = $derived(mentionMatches.slice(0, 10));
  const mentionTotal = $derived(mentionMatches.length);

  function memberDisplay(member: string): string {
    const i = member.indexOf(":");
    return i === -1 ? member : member.slice(i + 1);
  }

  function roomLabel(room: ChatRoom): string {
    if (room.kind === "room") return room.name ?? "room";
    return room.members.map(memberDisplay).join(" ↔ ");
  }

  /** One-line room-list preview. Fence markers are structural, not content,
   *  so keep them out of the preview while leaving the code text readable. */
  function preview(body: string): string {
    return body
      .replace(/```+[A-Za-z0-9_+.#-]*/g, " ")
      .replace(/\s+/g, " ")
      .trim();
  }

  function roomTint(room: ChatRoom): string {
    const agent = room.members.find((m) => m.startsWith("agent:"));
    return agent ? agentColor(memberDisplay(agent)) : "var(--ink-3)";
  }

  async function deleteMessage(message: ChatMessage) {
    if (deleting != null) return;
    if (!confirm("Delete this message? It disappears for everyone.")) return;
    deleting = message.id;
    try {
      await api.deleteChatMessage(message.id);
      messages = messages.filter((m) => m.id !== message.id);
      void loadRooms();
      store.info("Message deleted");
    } catch (e) {
      store.flash(`Couldn't delete: ${errMsg(e)}`);
    } finally {
      deleting = null;
    }
  }

  async function compactRoom() {
    if (selectedId == null || compacting) return;
    if (!confirm("Compact this room? The model will summarize the visible messages and hide them.")) return;
    compacting = true;
    store.info("Compacting room, this can take a minute...");
    try {
      await api.compactChatRoom(selectedId);
      await loadMessages(selectedId);
      await loadRooms();
      store.info("Room compacted");
    } catch (e) {
      store.flash(`Couldn't compact: ${errMsg(e)}`);
    } finally {
      compacting = false;
    }
  }

  function openMerge() {
    if (!selected || selected.kind !== "room" || selected.name === "lobby") return;
    mergeName = selected.name ?? "";
    mergeSources = [];
    mergeOpen = true;
  }

  async function mergeRooms() {
    if (!selected || merging) return;
    if (!mergeSources.length) {
      store.flash("Pick at least one project channel to merge");
      return;
    }
    const name = mergeName.trim();
    if (!name) {
      store.flash("Channel name is required");
      return;
    }
    merging = true;
    try {
      await api.mergeChatRooms(selected.id, mergeSources, { name });
      mergeOpen = false;
      await loadRooms();
      await loadMessages(selected.id);
      store.info("Channels merged");
    } catch (e) {
      store.flash(`Couldn't merge: ${errMsg(e)}`);
    } finally {
      merging = false;
    }
  }

  function mentionParts(body: string) {
    const out: Array<{ text: string; mention: boolean; everyone: boolean }> = [];
    const re = /@([A-Za-z0-9_-]+)/g;
    let last = 0;
    let match: RegExpExecArray | null;
    while ((match = re.exec(body))) {
      if (match.index > last) {
        out.push({ text: body.slice(last, match.index), mention: false, everyone: false });
      }
      out.push({
        text: match[0],
        mention: true,
        everyone: match[1].toLowerCase() === "everyone",
      });
      last = match.index + match[0].length;
    }
    if (last < body.length) {
      out.push({ text: body.slice(last), mention: false, everyone: false });
    }
    return out;
  }

  function fallbackMentions(): ChatMention[] {
    return knownAgents.map((name) => ({
      name,
      slug: name.replace(/\s+/g, "-").toLowerCase(),
      kind: "agent" as const,
    }));
  }

  async function loadMentions() {
    if (mentionsLoading) return;
    mentionsLoading = true;
    try {
      const list = await api.chatMentions();
      mentions = list.length ? list : fallbackMentions();
    } catch {
      mentions = fallbackMentions();
    } finally {
      mentionsLoading = false;
    }
  }

  async function loadRoomMentions(room: number) {
    try {
      const list = await api.chatMentions(room);
      if (selectedId === room) roomMentions = { room, list };
    } catch {
      if (selectedId === room) roomMentions = { room, list: [] };
    }
  }

  function updateMention() {
    if (!inputEl) return;
    const caret = inputEl.selectionStart ?? draft.length;
    const before = draft.slice(0, caret);
    const at = before.lastIndexOf("@");
    if (at === -1) {
      mentionState = null;
      return;
    }
    const query = before.slice(at + 1);
    if (!/^[A-Za-z0-9_-]*$/.test(query)) {
      mentionState = null;
      return;
    }
    if (at > 0 && !/\s/.test(before[at - 1])) {
      mentionState = null;
      return;
    }
    mentionState = { start: at, query: query.toLowerCase() };
    mentionIndex = 0;
    if (selectedId != null && roomMentions?.room !== selectedId) void loadRoomMentions(selectedId);
  }

  function chooseMention(item: ChatMention) {
    if (!mentionState) return;
    const caret = inputEl?.selectionStart ?? draft.length;
    const next =
      draft.slice(0, mentionState.start) + "@" + item.slug + " " + draft.slice(caret);
    const position = mentionState.start + item.slug.length + 2;
    draft = next;
    mentionState = null;
    void tick().then(() => {
      inputEl?.focus();
      inputEl?.setSelectionRange(position, position);
    });
  }

  function onComposerKey(event: KeyboardEvent) {
    if (mentionState && mentionItems.length) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        mentionIndex = (mentionIndex + 1) % mentionItems.length;
      } else if (event.key === "ArrowUp") {
        event.preventDefault();
        mentionIndex = (mentionIndex - 1 + mentionItems.length) % mentionItems.length;
      } else if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        const item = mentionItems[Math.min(mentionIndex, mentionItems.length - 1)];
        if (item) chooseMention(item);
      } else if (event.key === "Escape") {
        mentionState = null;
      }
      return;
    }
    // BB-243: Enter inserts a newline so a code fence or any multi-line
    // message can be authored. Ctrl/Cmd+Enter sends; the Send button also
    // works for anyone who never learned the shortcut.
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
      event.preventDefault();
      void send();
    }
  }

  // Grow the composer with its content up to the CSS max-height, then scroll.
  function fitComposer() {
    if (!inputEl) return;
    inputEl.style.height = "auto";
    const scroll = inputEl.scrollHeight;
    if (!scroll) return;
    const border = inputEl.offsetHeight - inputEl.clientHeight;
    inputEl.style.height = scroll + border + "px";
  }
  $effect(() => {
    void draft;
    void inputEl;
    const id = requestAnimationFrame(fitComposer);
    return () => cancelAnimationFrame(id);
  });

  async function deleteRoom() {
    if (!selected || deletingRoom != null) return;
    const target = selected;
    if (target.kind === "room" && target.name === "lobby") return;
    const label = target.kind === "dm" ? "this DM for both members" : `#${target.name} for everyone`;
    if (!confirm(`Delete ${label}? The messages are removed too.`)) return;
    deletingRoom = target.id;
    try {
      await api.deleteChatRoom(target.id);
      await loadRooms();
      store.info("Room deleted");
    } catch (e) {
      store.flash(`Couldn't delete room: ${errMsg(e)}`);
    } finally {
      deletingRoom = null;
    }
  }

  async function loadSubs() {
    try {
      subs = await api.getChatPushSubs();
    } catch {
      /* best-effort */
    }
  }

  async function togglePush(room: ChatRoom) {
    const enabled = !subs.includes(room.id);
    try {
      await api.setChatPushSub(String(room.id), enabled);
      await loadSubs();
      store.info(enabled ? `Push on for #${room.name}` : `Push off for #${room.name}`);
    } catch (e) {
      store.flash(`Couldn't change push: ${errMsg(e)}`);
    }
  }

  async function loadRooms() {
    const seq = ++roomRequestSeq;
    try {
      const next = await store.loadChatRooms();
      // Latest-request-wins: a response that started before a newer one
      // already applied (for example the snapshot taken before a DM existed)
      // is stale even if it resolves last.
      if (seq < appliedRoomSeq) return;
      appliedRoomSeq = seq;
      rooms = next;
      // Never steal an explicit pick. The initial load and a deep link can
      // race; an already selected room that still exists must win.
      if (selectedId != null && next.some((r) => r.id === selectedId)) {
        pendingPick = null;
        return;
      }
      // A DM deep link creates its room server-side, but the initial list
      // fetch may have started before that. Keep the pick during the short
      // settle window instead of falling back to the lobby.
      if (pendingPick != null && Date.now() - pendingPickAt < 5_000) return;
      pendingPick = null;
      selectedId = next.find((r) => r.name === "lobby")?.id ?? next[0]?.id ?? null;
      // The open room is gone, for example because a project was unshared. Do
      // not leave its messages on screen under another room's name.
      messages = [];
      void loadMessages(selectedId);
    } catch {
      /* keep the current list */
    }
  }

  async function loadMessages(id: number | null, after?: number) {
    if (id == null) {
      messages = [];
      return;
    }
    try {
      const next = await api.listChatMessages(
        id,
        after == null ? { limit: 300 } : { after, limit: 300 },
      );
      if (selectedId !== id) return;
      if (after == null) {
        messages = next;
      } else if (next.length) {
        // Incremental fetch: append only what this client has not seen yet.
        const seen = new Set(messages.map((m) => m.id));
        const fresh = next.filter((m) => !seen.has(m.id));
        if (fresh.length) messages = [...messages, ...fresh];
      }
      // The fetch itself advances the server's read receipt, but that write
      // is queued in the background. Clear the badge here so opening a room
      // does not leave a stale count until the next poll (BB-205). The store
      // remembers the read point, so a room-list response taken before the
      // receipt landed cannot put the badge back.
      const newest = messages[messages.length - 1]?.id;
      if (newest) {
        rooms = rooms.map((r) => (r.id === id && r.unread ? { ...r, unread: 0 } : r));
        store.markChatRoomRead(id, newest);
      }
    } catch {
      /* ignore */
    }
  }

  /** Coalesce SSE bursts into one room-list refresh and, when the event was
   *  for the open room, one incremental message fetch. */
  function scheduleReload() {
    clearTimeout(reloadTimer);
    reloadTimer = setTimeout(() => {
      if (selectedId != null && store.chatRoom === selectedId) {
        const last = messages[messages.length - 1]?.id;
        void loadMessages(selectedId, last).then(() => loadRooms());
      } else {
        void loadRooms();
      }
    }, 250);
  }

  async function pick(id: number) {
    pendingPick = id;
    pendingPickAt = Date.now();
    selectedId = id;
    if (narrow) roomsOpen = false;
    await loadRooms();
    // The initial room load may have resolved during the await above; the
    // explicit pick is authoritative when the room exists. pendingPick is
    // cleared only by loadRooms once a list containing the room applies, so a
    // response from before the room existed cannot unlock the lobby fallback.
    if (!rooms.some((r) => r.id === id)) return;
    selectedId = id;
    // Keep the address bar on the copyable /chat?dm=<agent> link.
    store.updateChatUrl(store.chatDmAgent(rooms.find((r) => r.id === id)), true);
    await loadMessages(id);
  }

  /** Open or create the DM for a deep link, then land on it. */
  async function openAgentDm(agentName: string) {
    try {
      const room = await api.openDm(agentName);
      await pick(room.id);
    } catch (e) {
      store.flash(`Couldn't open the DM: ${errMsg(e)}`);
    }
  }

  async function onFiles(e: Event) {
    const input = e.target as HTMLInputElement;
    const files = Array.from(input.files ?? []);
    input.value = "";
    if (!files.length) return;
    uploading = true;
    try {
      for (const file of files) {
        const uploaded = await api.uploadChatFile(file);
        pending = [...pending, uploaded];
      }
    } catch (err) {
      store.flash(`Couldn't upload: ${errMsg(err)}`);
    } finally {
      uploading = false;
    }
  }

  function dropPending(id: number) {
    pending = pending.filter((p) => p.id !== id);
  }

  function humanSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
    return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  }

  function isImage(mime: string): boolean {
    return /^image\/(png|jpeg|gif|webp)$/.test(mime);
  }

  async function send() {
    // Keep interior newlines and indentation verbatim so a pasted code block
    // survives; only trailing whitespace is dropped.
    const body = draft.replace(/\s+$/, "");
    if ((!body.trim() && !pending.length) || selectedId == null || sending) return;
    sending = true;
    try {
      const last = messages[messages.length - 1]?.id;
      await api.postChatMessage({
        room: String(selectedId),
        body,
        uploads: pending.map((p) => p.id),
      });
      draft = "";
      pending = [];
      mentionState = null;
      // Fetch just the new tail; the SSE echo is deduped by id.
      await Promise.all([loadMessages(selectedId, last), loadRooms()]);
    } catch (e) {
      store.flash(`Couldn't send: ${errMsg(e)}`);
    } finally {
      sending = false;
    }
  }

  async function createRoom() {
    if (!roomName.trim()) return;
    try {
      const room = await api.createChatRoom(roomName.trim(), roomDesc.trim() || undefined);
      newRoom = false;
      roomName = "";
      roomDesc = "";
      await loadRooms();
      pick(room.id);
    } catch (e) {
      store.flash(`Couldn't create the room: ${errMsg(e)}`);
    }
  }

  async function openDm() {
    if (!dmTarget) return;
    try {
      const room = await api.openDm(dmTarget);
      dmPicker = false;
      dmTarget = "";
      await loadRooms();
      pick(room.id);
    } catch (e) {
      store.flash(`Couldn't open the DM: ${errMsg(e)}`);
    }
  }

  function when(ts: string): string {
    const d = new Date(ts);
    const today = new Date().toDateString() === d.toDateString();
    return today
      ? d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" })
      : d.toLocaleDateString(undefined, { month: "short", day: "numeric" }) +
          " " +
          d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
  }

  onMount(() => {
    const mq = window.matchMedia("(max-width: 860px)");
    const apply = () => {
      narrow = mq.matches;
      if (!narrow) roomsOpen = true;
    };
    apply();
    mq.addEventListener("change", apply);
    void loadSubs();
    void loadRooms().then(() => loadMessages(selectedId));
    // SSE is the live path; this is only a fallback for a dropped stream.
    const t = setInterval(() => {
      if (document.hidden) return;
      void loadRooms();
      const last = messages[messages.length - 1]?.id;
      void loadMessages(selectedId, last);
    }, 30_000);
    return () => {
      clearInterval(t);
      clearTimeout(reloadTimer);
      mq.removeEventListener("change", apply);
    };
  });

  // SSE nudge: throttle, and only touch the messages of the open room.
  $effect(() => {
    void store.chatTick;
    scheduleReload();
  });

  // DM deep link from an agent card or a cold /chat?dm=<agent> load: create
  // the room if needed, then land on it. pick() owns the selection race.
  $effect(() => {
    const agent = store.chatDm;
    if (!agent) return;
    store.chatDm = null;
    void openAgentDm(agent);
  });

  // Deep link from the agent activity panel: switch rooms, wait for that
  // room's messages to load, then scroll the linked message into view. The
  // auto-bottom effect is suppressed until that scroll finishes, otherwise a
  // room switch would land at the newest message instead of the linked one.
  $effect(() => {
    const target = store.chatFocus;
    if (!target) return;
    store.chatFocus = null;
    if (target.message == null) {
      void pick(target.room).then(async () => {
        await tick();
        if (scroller) scroller.scrollTop = scroller.scrollHeight;
      });
      return;
    }
    suppressBottom = true;
    void (async () => {
      await pick(target.room);
      await tick();
      const element = document.getElementById(`bb-msg-${target.message}`);
      element?.scrollIntoView({ block: "center", behavior: "smooth" });
      suppressBottom = false;
    })();
  });

  // Keep the newest message in view, except while a deep-link scroll is
  // pending.
  $effect(() => {
    void messages.length;
    if (suppressBottom) return;
    if (scroller) scroller.scrollTop = scroller.scrollHeight;
  });
</script>

<div class="chat" class:narrow class:rooms-open={roomsOpen}>
  <aside class="rooms" aria-label="Chat rooms">
    <!-- DMs first: with a dozen rooms the DM section otherwise starts below
         the fold at 1680 and its unread badges are invisible (BB-204). Every
         room still renders, just ordered by reachability. -->
    <header class="sect">
      <span class="sh">DMs</span>
      <button
        class="mini"
        title="New DM"
        aria-label="New DM"
        onclick={() => {
          dmPicker = !dmPicker;
          if (dmPicker) void loadMentions();
        }}
      >+</button>
    </header>

    {#if dmPicker}
      <form class="newroom" onsubmit={(e) => { e.preventDefault(); void openDm(); }}>
        <select class="field" bind:value={dmTarget} aria-label="Person or agent to DM">
          <option value="">pick a person or agent…</option>
          {#each dmTargets as t (t.kind + ":" + t.value)}
            <option value={t.value}>{t.kind === "human" ? `@${t.label}` : t.label}</option>
          {/each}
        </select>
        <button class="btn sm primary" type="submit" disabled={!dmTarget}>Open</button>
      </form>
    {/if}

    {#each dms as r (r.id)}
      <button class="room dm" class:on={r.id === selectedId} data-room={r.id} data-kind="dm" onclick={() => pick(r.id)} style="--tint:{roomTint(r)}">
        <span class="dmDot"></span>
        <span class="rname">{roomLabel(r)}</span>
        {#if r.unread > 0}<span class="unread" title="{r.unread} unread">{r.unread > 99 ? "99+" : r.unread}</span>{/if}
        {#if r.last_message}<span class="rprev">{memberDisplay(r.last_message.author_member)}: {preview(r.last_message.body)}</span>{/if}
      </button>
    {/each}
    {#if !dms.length}<p class="none">No DMs yet</p>{/if}

    {#if store.isOwner || shared.length}
      <header class="sect roomhead">
        <span class="sh">Rooms</span>
        {#if store.isOwner}
          <button class="mini" title="New room" aria-label="New room" onclick={() => (newRoom = !newRoom)}>+</button>
        {/if}
      </header>
    {/if}

    {#if newRoom}
      <form class="newroom" onsubmit={(e) => { e.preventDefault(); void createRoom(); }}>
        <input class="field" placeholder="room-name" bind:value={roomName} aria-label="Room name" />
        <input class="field" placeholder="what is it for? (optional)" bind:value={roomDesc} aria-label="Room description" />
        <button class="btn sm primary" type="submit">Create</button>
      </form>
    {/if}

    {#each shared as r (r.id)}
      <button class="room" class:on={r.id === selectedId} data-room={r.id} data-kind="room" onclick={() => pick(r.id)} style="--tint:{roomTint(r)}">
        <span class="hash">#</span>
        <span class="rname">{r.name}</span>
        {#if r.unread > 0}<span class="unread" title="{r.unread} unread">{r.unread > 99 ? "99+" : r.unread}</span>{/if}
        {#if r.last_message}<span class="rprev">{memberDisplay(r.last_message.author_member)}: {preview(r.last_message.body)}</span>{/if}
      </button>
    {/each}
  </aside>

  <section class="main">
    {#if selected}
      <header class="mhead">
        {#if narrow}
          <button class="back" aria-label="Back to rooms" onclick={() => (roomsOpen = true)}>
            <svg viewBox="0 0 16 16" aria-hidden="true"><path d="m10 3-5 5 5 5" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" /></svg>
          </button>
        {/if}
        <div>
          <h2>{selected.kind === "room" ? `#${selected.name}` : roomLabel(selected)}</h2>
          {#if selected.description}<p class="desc">{selected.description}</p>{/if}
        </div>
        {#if selected.kind === "room"}
          {#if store.isOwner && selected.name !== "lobby"}
            <button class="compact" onclick={openMerge}>merge</button>
          {/if}
          {#if store.isOwner}
            <button class="compact" disabled={compacting} onclick={() => void compactRoom()}>
              {compacting ? "compacting..." : "compact"}
            </button>
          {/if}
          <button
            class="push"
            class:on={subs.includes(selected.id)}
            title={subs.includes(selected.id) ? "Push notifications on for this room" : "Turn on push for this room"}
            aria-pressed={subs.includes(selected.id)}
            onclick={() => void togglePush(selected)}
          >
            <svg viewBox="0 0 16 16" aria-hidden="true">
              <path d="M8 2.2a4 4 0 0 1 4 4v3l1.2 2H2.8L4 9.2v-3a4 4 0 0 1 4-4zM6.4 12.4a1.6 1.6 0 0 0 3.2 0" fill={subs.includes(selected.id) ? "currentColor" : "none"} stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" />
            </svg>
            {subs.includes(selected.id) ? "push on" : "push off"}
          </button>
        {/if}
        {#if store.isOwner && selected.project_id == null && selected.name !== "lobby"}
          <button
            class="danger"
            disabled={deletingRoom === selected.id}
            onclick={() => void deleteRoom()}
          >
            {deletingRoom === selected.id ? "deleting..." : "delete"}
          </button>
        {/if}
        <span class="members" title={selected.members.map(memberDisplay).join(", ") || "Members"}>
          {selected.kind === "dm" ? "DM" : selected.project_id != null ? "project" : "shared room"}
        </span>
      </header>

      <div class="messages" bind:this={scroller}>
        {#each messages as m (m.id)}
          {#if m.message_kind === "summary"}
            <div class="summary">
              <div class="stitle">
                <span>Compacted summary</span>
                <span>{when(m.created_at)}</span>
                <button
                  class="msgdel"
                  title="Delete summary"
                  aria-label="Delete summary"
                  disabled={deleting === m.id}
                  onclick={() => void deleteMessage(m)}
                >delete</button>
              </div>
              <div class="sbody">{m.body}</div>
            </div>
          {:else}
            <div class="msg" id={`bb-msg-${m.id}`} class:me={m.author_member === `human:${store.me?.login?.toLowerCase()}`}>
              <span class="who" style="--tint:{m.author_kind === 'agent' ? agentColor(m.author_display) : 'var(--accent)'}">
                {m.author_display}
                {#if m.author_kind === "human"}<span class="tag">human</span>{/if}
              </span>
              <div class="content">
                {#if m.body}
                  <div class="body">
                    {#each splitFencedCode(m.body) as part}
                      {#if part.type === "code"}
                        <div class="codeblock">
                          {#if part.lang}<span class="lang">{part.lang}</span>{/if}
                          <pre><code>{part.text}</code></pre>
                        </div>
                      {:else}
                        <span class="prose">
                          {#each mentionParts(part.text) as piece}
                            {#if piece.mention}
                              <span class="mention" class:everyone={piece.everyone}>{piece.text}</span>
                            {:else}{piece.text}{/if}
                          {/each}
                        </span>
                      {/if}
                    {/each}
                  </div>
                {/if}
                {#if m.attachments.length}
                  <div class="atts">
                    {#each m.attachments as a (a.id)}
                      {#if isImage(a.mime)}
                        <a class="img" href={`/api/chat/uploads/${a.id}`} target="_blank" rel="noreferrer" title={a.filename}>
                          <img src={`/api/chat/uploads/${a.id}`} alt={a.filename} loading="lazy" />
                        </a>
                      {:else}
                        <a class="file" href={`/api/chat/uploads/${a.id}`} target="_blank" rel="noreferrer" title={a.filename}>
                          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 1.8h5.2L13 5.6v8.6H4z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" /><path d="M9 1.8v4h4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" /></svg>
                          <span class="fname">{a.filename}</span>
                          <span class="fsize">{humanSize(a.size)}</span>
                        </a>
                      {/if}
                    {/each}
                  </div>
                {/if}
              </div>
              <span class="at">
                {when(m.created_at)}
                {#if store.isOwner || m.author_member === `human:${store.me?.login?.toLowerCase()}`}
                  <button
                    class="msgdel"
                    title="Delete message"
                    aria-label="Delete message"
                    disabled={deleting === m.id}
                    onclick={() => void deleteMessage(m)}
                  >delete</button>
                {/if}
              </span>
            </div>
          {/if}
        {:else}
          <p class="empty">
            {selected.kind === "room" ? "Say something to the room." : "Start the DM."}
          </p>
        {/each}
      </div>

      {#if pending.length || uploading}
        <div class="pending">
          {#each pending as p (p.id)}
            <span class="pchip">
              {#if isImage(p.mime)}
                <img src={`/api/chat/uploads/${p.id}`} alt="" />
              {:else}
                <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4 1.8h5.2L13 5.6v8.6H4z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" /><path d="M9 1.8v4h4" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round" /></svg>
              {/if}
              <span class="pname">{p.filename}</span>
              <button type="button" aria-label="Remove {p.filename}" onclick={() => dropPending(p.id)}>×</button>
            </span>
          {/each}
          {#if uploading}<span class="pupload">uploading…</span>{/if}
        </div>
      {/if}
      <form class="composer" onsubmit={(e) => { e.preventDefault(); void send(); }}>
        <input
          class="fileinput"
          type="file"
          multiple
          bind:this={fileEl}
          onchange={onFiles}
          aria-label="Attach files"
        />
        <button
          class="btn ghost attach"
          type="button"
          title="Attach files (max 10 MB each)"
          aria-label="Attach files"
          onclick={() => fileEl?.click()}
        >+</button>
        <div class="fieldwrap">
          <textarea
            class="field"
            rows="1"
            placeholder={selected.kind === "room" ? `Message #${selected.name}` : "Message the DM"}
            bind:value={draft}
            bind:this={inputEl}
            oninput={updateMention}
            onkeydown={onComposerKey}
            onblur={() => setTimeout(() => (mentionState = null), 150)}
            aria-label="Message"
            autocomplete="off"
          ></textarea>
          {#if mentionState && mentionItems.length}
            <div class="mentions" role="listbox" aria-label="Mention suggestions">
              {#each mentionItems as item, i}
                <button
                  type="button"
                  class:on={i === mentionIndex}
                  title="@{item.slug}"
                  onmousedown={(e) => { e.preventDefault(); chooseMention(item); }}
                >
                  <span class="mat">@{item.slug}</span>
                  <span class="mkind">{item.kind}</span>
                </button>
              {/each}
              {#if mentionTotal > mentionItems.length}
                <div class="mention-more">
                  {mentionTotal} matches: showing {mentionItems.length}, keep typing to narrow
                </div>
              {/if}
            </div>
          {/if}
        </div>
        <button
          class="btn primary"
          type="submit"
          title="Send (Ctrl+Enter); Enter adds a newline"
          disabled={sending || (!draft.trim() && !pending.length)}
        >Send</button>
      </form>
    {:else}
      <p class="empty">Pick a room.</p>
    {/if}
  </section>

  {#if mergeOpen && selected}
    <div class="mergeback" onclick={() => (mergeOpen = false)}>
      <form
        class="mergedlg"
        onclick={(e) => e.stopPropagation()}
        onsubmit={(e) => {
          e.preventDefault();
          void mergeRooms();
        }}
      >
        <h3>Merge project channels</h3>
        <label class="mlabel">
          Channel name
          <input class="field" bind:value={mergeName} aria-label="Merged channel name" />
        </label>
        <p class="mnote">
          Pick project channels to fold into #{mergeName || selected.name}. Their messages move here,
          and future messages from those projects land here. Anyone on any merged project can read
          this channel. The source channels are removed.
        </p>
        <div class="mrow">
          <span>Project channels ({mergeCandidates.length})</span>
          <button type="button" class="linkbtn" onclick={() => (mergeSources = mergeCandidates.map((r) => r.id))}>select all</button>
          <button type="button" class="linkbtn" onclick={() => (mergeSources = [])}>clear</button>
        </div>
        <div class="mlist">
          {#each mergeCandidates as r (r.id)}
            <label class="mcheck">
              <input type="checkbox" bind:group={mergeSources} value={r.id} />
              <span>#{r.name}</span>
            </label>
          {:else}
            <p class="mnote">No other project channels to merge.</p>
          {/each}
        </div>
        <div class="mactions">
          <button type="button" class="btn sm" onclick={() => (mergeOpen = false)}>cancel</button>
          <button type="submit" class="btn sm primary" disabled={merging || !mergeSources.length || !mergeName.trim()}>
            {merging ? "merging..." : "merge"}
          </button>
        </div>
      </form>
    </div>
  {/if}
</div>

<style>
  .chat {
    height: 100%;
    display: grid;
    grid-template-columns: 236px minmax(0, 1fr);
    min-height: 0;
  }

  .rooms {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 10px;
    border-right: 1px solid var(--line);
    background: var(--sunk);
    overflow-y: auto;
    min-height: 0;
  }
  .rooms header {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 6px 6px;
  }
  /* Section labels stay put while the list scrolls, so a DM or room section
     remains identifiable past the fold. */
  .rooms header.sect {
    position: sticky;
    top: 0;
    z-index: 2;
    background: var(--sunk);
  }
  .roomhead {
    margin-top: 10px;
  }
  .sh {
    font: 500 10px/1 var(--font-mono);
    letter-spacing: 0.12em;
    text-transform: uppercase;
    color: var(--ink-3);
    flex: 1;
  }
  .mini {
    width: 20px;
    height: 20px;
    border: 0;
    border-radius: 5px;
    background: none;
    color: var(--ink-3);
    font-size: 15px;
    line-height: 1;
  }
  .mini:hover {
    background: var(--raise);
    color: var(--ink);
  }
  .newroom {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 6px;
    margin-bottom: 4px;
    border: 1px dashed var(--line-2);
    border-radius: 8px;
  }
  .newroom .field {
    width: 100%;
    font-size: 12px;
    padding: 5px 7px;
  }
  /* One grid row for the marker, name and badge, a second for the preview.
     The old column flex stacked the hash on its own line, which is what made
     every row 63-68px tall at 1680 (BB-204). */
  .room {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    column-gap: 5px;
    row-gap: 2px;
    width: 100%;
    padding: 6px 8px;
    border: 0;
    border-radius: 7px;
    background: none;
    text-align: left;
    min-width: 0;
  }
  .room:hover {
    background: color-mix(in srgb, var(--ink) 4.5%, transparent);
  }
  .room.on {
    background: var(--raise);
    box-shadow: inset 2px 0 0 var(--tint, var(--accent));
  }
  .rname {
    min-width: 0;
    font-size: 12.5px;
    font-weight: 550;
    color: var(--ink);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .hash {
    color: var(--ink-3);
    font: 500 11px/1 var(--font-mono);
  }
  .dmDot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--tint, var(--ink-3));
    /* Reserve the marker column so DM names line up with room names. */
    visibility: hidden;
  }
  .room.dm .rname {
    padding-left: 2px;
  }
  .unread {
    min-width: 16px;
    height: 16px;
    padding: 0 4px;
    border-radius: 99px;
    background: var(--accent);
    color: var(--on-accent);
    font: 600 9.5px/16px var(--font-mono);
    text-align: center;
    flex: none;
  }
  .rprev {
    grid-column: 1 / -1;
    font: 400 10.5px/1.3 var(--font-mono);
    color: var(--ink-3);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    max-width: 100%;
  }
  .none {
    margin: 4px 8px;
    font-size: 11.5px;
    color: var(--ink-3);
  }

  .main {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
  }
  .mhead {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 10px 16px;
    border-bottom: 1px solid var(--line);
  }
  .mhead h2 {
    margin: 0;
    font: 650 16px/1.2 var(--font-display);
  }
  .desc {
    margin: 3px 0 0;
    font-size: 12px;
    color: var(--ink-3);
  }
  .push {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border: 1px solid var(--line-2);
    background: none;
    color: var(--ink-3);
    border-radius: 6px;
    padding: 4px 8px;
    font: 500 10px/1 var(--font-mono);
  }
  .push:hover {
    color: var(--ink-dim);
  }
  .push.on {
    color: var(--accent);
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
    background: var(--accent-soft);
  }
  .push svg {
    width: 12px;
    height: 12px;
  }
  .members {
    margin-left: auto;
    font: 400 10px/1 var(--font-mono);
    color: var(--ink-3);
    text-transform: uppercase;
    letter-spacing: 0.06em;
  }
  .messages {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 14px 16px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .msg {
    display: grid;
    grid-template-columns: 130px minmax(0, 1fr) auto;
    gap: 10px;
    align-items: baseline;
    padding: 5px 8px;
    border-radius: 7px;
  }
  .msg:hover {
    background: color-mix(in srgb, var(--ink) 3%, transparent);
  }
  .who {
    font: 600 11px/1.4 var(--font-mono);
    color: var(--tint, var(--ink-dim));
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tag {
    margin-left: 5px;
    font: 500 8.5px/1 var(--font-mono);
    color: var(--ink-3);
    border: 1px solid var(--line-2);
    border-radius: 3px;
    padding: 1px 3px;
    text-transform: uppercase;
  }
  .content {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .atts {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: 7px;
  }
  .img {
    display: block;
    border-radius: 8px;
    overflow: hidden;
    border: 1px solid var(--line);
    line-height: 0;
  }
  .img img {
    max-width: 260px;
    max-height: 200px;
    object-fit: cover;
    display: block;
  }
  .file {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 320px;
    padding: 5px 8px;
    border: 1px solid var(--line);
    border-radius: 7px;
    background: var(--raise);
    color: var(--ink-dim);
    text-decoration: none;
    font: 400 11px/1.3 var(--font-mono);
  }
  .file:hover {
    border-color: var(--line-2);
    color: var(--ink);
  }
  .file svg {
    width: 13px;
    height: 13px;
    flex: none;
  }
  .fname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .fsize {
    color: var(--ink-3);
    flex: none;
  }
  .fileinput {
    display: none;
  }
  .attach {
    width: 30px;
    padding: 0;
    justify-content: center;
    font-size: 16px;
    flex: none;
  }
  .pending {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    padding: 8px 16px 0;
  }
  .pchip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 220px;
    padding: 3px 6px 3px 4px;
    border: 1px solid var(--line-2);
    border-radius: 6px;
    background: var(--raise);
    font: 400 10.5px/1.2 var(--font-mono);
    color: var(--ink-dim);
  }
  .pchip img {
    width: 18px;
    height: 18px;
    border-radius: 4px;
    object-fit: cover;
  }
  .pchip svg {
    width: 12px;
    height: 12px;
  }
  .pname {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .pchip button {
    border: 0;
    background: none;
    color: var(--ink-3);
    font-size: 13px;
    line-height: 1;
    padding: 0;
  }
  .pchip button:hover {
    color: var(--danger);
  }
  .pupload {
    font: 400 10.5px/1 var(--font-mono);
    color: var(--ink-3);
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    line-height: 1.5;
    color: var(--ink);
    min-width: 0;
  }
  .prose {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .codeblock {
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--sunk);
    overflow: hidden;
    min-width: 0;
  }
  .codeblock .lang {
    display: block;
    padding: 5px 10px 0;
    font: 500 9.5px/1.4 var(--font-mono);
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--ink-3);
  }
  .codeblock pre {
    margin: 0;
    padding: 7px 10px 9px;
    overflow-x: auto;
    font: 400 12px/1.55 var(--font-mono);
    color: var(--ink);
    tab-size: 2;
  }
  .codeblock code {
    font: inherit;
    white-space: pre;
    overflow-wrap: normal;
  }
  .at {
    font: 400 9.5px/1 var(--font-mono);
    color: var(--ink-3);
    white-space: nowrap;
  }
  .empty {
    margin: auto;
    color: var(--ink-3);
    font-size: 12.5px;
  }
  .composer {
    display: flex;
    gap: 8px;
    align-items: flex-end;
    padding: 10px 16px 14px;
    border-top: 1px solid var(--line);
  }
  .composer .field {
    flex: 1;
    min-height: 30px;
    max-height: 40vh;
    padding: 5px 9px;
    resize: none;
    overflow-y: auto;
    font: inherit;
    font-size: 13px;
    line-height: 1.45;
  }
  .btn.sm {
    height: 26px;
    padding: 0 9px;
    font-size: 11.5px;
  }

  .back {
    display: grid;
    place-items: center;
    width: 30px;
    height: 30px;
    flex: none;
    border: 0;
    border-radius: 7px;
    background: none;
    color: var(--ink-dim);
    padding: 0;
  }
  .back:hover {
    background: var(--raise);
    color: var(--ink);
  }
  .back svg {
    width: 16px;
    height: 16px;
  }

  .compact {
    height: 24px;
    padding: 0 8px;
    border: 1px solid var(--line-2);
    border-radius: 6px;
    background: none;
    color: var(--ink-3);
    font: 500 10.5px/1 var(--font-mono);
  }
  .compact:hover:not(:disabled) {
    color: var(--accent);
    border-color: var(--accent);
  }
  .compact:disabled {
    opacity: 0.6;
  }
  .msgdel {
    margin-left: 6px;
    padding: 0;
    border: 0;
    background: none;
    color: var(--ink-3);
    font: 400 9.5px/1 var(--font-mono);
    opacity: 0;
  }
  .msg:hover .msgdel,
  .summary:hover .msgdel {
    opacity: 1;
  }
  .msgdel:hover {
    color: var(--danger);
  }
  .summary {
    margin: 10px 8px;
    padding: 10px 12px;
    border: 1px dashed var(--line-2);
    border-radius: 8px;
    background: var(--sunk);
  }
  .stitle {
    display: flex;
    align-items: baseline;
    gap: 10px;
    font: 600 9.5px/1.4 var(--font-mono);
    letter-spacing: 0.08em;
    text-transform: uppercase;
    color: var(--ink-3);
  }
  .stitle span:nth-child(2) {
    margin-left: auto;
    letter-spacing: 0;
    text-transform: none;
  }
  .sbody {
    margin-top: 6px;
    white-space: pre-wrap;
    font-size: 12.5px;
    line-height: 1.55;
    color: var(--ink-2);
  }
  .fieldwrap {
    position: relative;
    flex: 1;
    display: flex;
    min-width: 0;
  }
  .fieldwrap .field {
    flex: 1;
  }
  .mentions {
    position: absolute;
    left: 0;
    width: min(360px, 100%);
    bottom: calc(100% + 6px);
    z-index: 20;
    padding: 4px;
    max-height: 220px;
    overflow-y: auto;
    background: var(--surface);
    border: 1px solid var(--line-2);
    border-radius: 8px;
    box-shadow: 0 8px 24px rgb(0 0 0 / 0.18);
  }
  .mentions button {
    display: flex;
    width: 100%;
    align-items: baseline;
    justify-content: flex-start;
    gap: 10px;
    padding: 6px 8px;
    border: 0;
    border-radius: 5px;
    background: none;
    color: var(--ink-2);
    font-size: 12px;
    text-align: left;
  }
  .mentions button.on,
  .mentions button:hover {
    background: var(--raise);
    color: var(--ink);
  }
  .mat {
    font-family: var(--font-mono);
    color: var(--accent);
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .mention-more {
    padding: 5px 8px 3px;
    font: 400 10px/1.4 var(--font-mono);
    color: var(--ink-3);
  }
  .mkind {
    font-size: 9px;
    text-transform: uppercase;
    color: var(--ink-3);
  }
  .mention {
    padding: 0 3px;
    border-radius: 4px;
    color: var(--accent);
    background: color-mix(in srgb, var(--accent) 14%, transparent);
    font-weight: 600;
  }
  .mention.everyone {
    color: var(--danger);
    background: color-mix(in srgb, var(--danger) 14%, transparent);
  }
  .danger {
    height: 24px;
    padding: 0 8px;
    border: 1px solid var(--line-2);
    border-radius: 6px;
    background: none;
    color: var(--ink-3);
    font: 500 10.5px/1 var(--font-mono);
  }
  .danger:hover:not(:disabled) {
    color: var(--danger);
    border-color: var(--danger);
  }
  .danger:disabled {
    opacity: 0.6;
  }
  @media (max-width: 860px) {
    .msgdel {
      opacity: 1;
    }
    .chat.narrow {
      grid-template-columns: minmax(0, 1fr);
    }
    .chat.narrow .rooms,
    .chat.narrow .main {
      grid-column: 1;
      grid-row: 1;
    }
    .chat.narrow:not(.rooms-open) .rooms {
      display: none;
    }
    .chat.narrow.rooms-open .main {
      display: none;
    }
    .rooms {
      border-right: 0;
      padding: 12px 14px calc(12px + env(safe-area-inset-bottom, 0px));
    }
    .room {
      padding: 11px 10px;
    }
    .rname {
      font-size: 14px;
    }
    .rprev {
      font-size: 11.5px;
    }
    .mhead {
      padding: 10px 12px;
    }
    .messages {
      padding: 12px 12px;
    }
    .msg {
      grid-template-columns: minmax(0, 1fr) auto;
      gap: 4px 8px;
      padding: 7px 6px;
    }
    .who {
      grid-column: 1 / -1;
    }
    .composer {
      padding: 8px 12px calc(10px + env(safe-area-inset-bottom, 0px));
    }
    .img img {
      max-width: min(260px, 70vw);
    }
  }

  /* Mockup look. */
  .sect { background: transparent; }
  .sect .sh { font: 600 11.5px var(--font); text-transform: none; letter-spacing: 0; color: var(--faint); }
  .mini { background: #ffffff09; border: 1px solid var(--line); border-radius: 7px; padding: 0; justify-content: center; }
  .room { border: 1px solid transparent; border-radius: 10px; padding: 9px 11px; }
  .room.on { background: var(--soft); border-color: #f0a15455; box-shadow: none; color: var(--accent); }
  .compact, .push { font: 500 12px var(--font); padding: 2px 9px; border-radius: 7px; }
  .mhead .compact { margin-left: 8px; }
  .mhead div + .compact { margin-left: auto; }
  .mergeback { position: fixed; inset: 0; z-index: 60; display: flex; align-items: center; justify-content: center; background: #0008; }
  .mergedlg { width: min(440px, 92vw); max-height: 82vh; overflow: auto; display: flex; flex-direction: column; gap: 12px; padding: 18px; border: 1px solid var(--line-2); border-radius: 14px; background: var(--surface); color: var(--ink); box-shadow: 0 18px 50px #000a; }
  .mergedlg h3 { margin: 0; font: 600 16px var(--font); }
  .mlabel { display: flex; flex-direction: column; gap: 6px; font: 500 12px var(--font); color: var(--ink-2); }
  .mnote { margin: 0; font: 400 12px/1.45 var(--font); color: var(--ink-3); }
  .mrow { display: flex; align-items: center; gap: 8px; font: 500 12px var(--font); color: var(--ink-2); }
  .mrow span { flex: 1; }
  .mlist { display: flex; flex-direction: column; gap: 2px; max-height: 260px; overflow-y: auto; padding: 6px; border: 1px solid var(--line); border-radius: 8px; background: var(--sunk); }
  .mcheck { display: flex; align-items: center; gap: 8px; padding: 5px 6px; border-radius: 6px; font: 500 12px var(--font); color: var(--ink); cursor: pointer; }
  .mcheck:hover { background: var(--raise); }
  .linkbtn { border: 0; background: none; padding: 0 2px; color: var(--accent); font: 500 11px var(--font); cursor: pointer; }
  .mactions { display: flex; justify-content: flex-end; gap: 8px; }

  .msg { display: flex; flex-direction: column; align-items: flex-start; gap: 3px; max-width: 72%; padding: 0; }
  .msg:hover { background: none; }
  .msg .content { border: 1px solid var(--line); background: var(--surface); border-radius: 4px 14px 14px 14px; padding: 9px 12px; max-width: 100%; min-width: 0; }
  .msg.me { align-self: flex-end; align-items: flex-end; }
  .msg.me .content { background: var(--soft); border-color: #f0a15430; border-radius: 14px 4px 14px 14px; }
  .msg .who { font: 500 12px var(--font); }
</style>
