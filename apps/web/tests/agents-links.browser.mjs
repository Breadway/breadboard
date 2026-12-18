import assert from "node:assert/strict";
import { chromium } from "playwright";

// Manual regression check for the orchestrator links on the Agents page.
// Run against a scratch server:
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 \
//   BREADBOARD_TEST_SESSION=<bb_session cookie> \
//   node apps/web/tests/agents-links.browser.mjs
//
// The fixture creates its own project, tall orchestrator and subagents, so it
// does not depend on the production board. The orchestrator claims 95
// issues, so the scratch server must run with raised claim caps:
// BREADBOARD_CLAIMS_MAX_EXCLUSIVE_PER_AGENT=500 and
// BREADBOARD_CLAIMS_MAX_EXCLUSIVE_PER_ORCHESTRATOR=2000 (the defaults are 10
// and 100, and the fixture otherwise hits the per-agent cap at claim 11).
// The production limit is not lifted for tests; only the scratch server's
// config is raised.

const base = process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7290";
const session = process.env.BREADBOARD_TEST_SESSION;
assert.ok(session, "BREADBOARD_TEST_SESSION must be a local test session cookie");

const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
  ...(process.env.BREADBOARD_CHROME_PATH ? { executablePath: process.env.BREADBOARD_CHROME_PATH } : {}),
});

try {
  const context = await browser.newContext({ viewport: { width: 1280, height: 1000 } });
  await context.addCookies([{ name: "bb_session", value: session, url: base }]);
  const page = await context.newPage();
  await page.goto(base);

  const stamp = Date.now().toString().slice(-6);
  const names = {
    orch: `big-orch-${stamp}`,
    orchSession: `ses_orch_${stamp}`,
    child: `little-sub-${stamp}`,
    childSession: `ses_little_${stamp}`,
    busy: `busy-sub-${stamp}`,
    busySession: `ses_busy_${stamp}`,
    orphan: `orphan-sub-${stamp}`,
    orphanSession: `ses_orphan_${stamp}`,
    missingParent: `ses_missing_${stamp}`,
    hidden: `hidden-sub-${stamp}`,
    hiddenSession: `ses_hidden_${stamp}`,
    paused: `paused-sub-${stamp}`,
    pausedSession: `ses_paused_${stamp}`,
    removed: `removed-sub-${stamp}`,
    removedSession: `ses_removed_${stamp}`,
  };

  const fixture = await page.evaluate(
    async ({ stamp, names }) => {
      const headers = { "content-type": "application/json" };
      const api = async (method, path, body) => {
        const response = await fetch(path, {
          method,
          headers,
          body: body === undefined ? undefined : JSON.stringify(body),
        });
        if (!response.ok) {
          const text = await response.text();
          const hint = text.includes("live exclusive claims")
            ? " (fixture needs 95 claims on one agent: restart the scratch server with BREADBOARD_CLAIMS_MAX_EXCLUSIVE_PER_AGENT=500 BREADBOARD_CLAIMS_MAX_EXCLUSIVE_PER_ORCHESTRATOR=2000)"
            : "";
          throw new Error(`${method} ${path}: ${response.status} ${text}${hint}`);
        }
        return response.status === 204 ? undefined : response.json();
      };
      const project = await api("POST", "/api/projects", { key: `O${stamp}`, name: `Orchestrators ${stamp}` });
      const issue = (title) => api("POST", "/api/issues", { title, project: project.key });
      const claim = async (agent, sessionId, count) => {
        for (let i = 0; i < count; i++) {
          const created = await issue(`${agent} ${stamp} ${i + 1}`);
          await api("POST", `/api/issues/${created.key}/claim`, {
            agent_name: agent,
            session_id: sessionId,
            message: `${agent} fixture`,
          });
        }
      };

      await api("POST", "/api/agents/register", {
        agent_name: names.orch,
        session_id: names.orchSession,
        host: "test",
        pid: 10,
      });
      await claim(names.orch, names.orchSession, 95);

      for (const [agent, sid] of [
        [names.child, names.childSession],
        [names.busy, names.busySession],
        [names.hidden, names.hiddenSession],
        [names.paused, names.pausedSession],
      ]) {
        await api("POST", "/api/agents/register", {
          agent_name: agent,
          session_id: sid,
          parent_session_id: names.orchSession,
          host: "test",
          pid: 11,
        });
      }
      await claim(names.busy, names.busySession, 2);
      await api("POST", "/api/agents/register", {
        agent_name: names.orphan,
        session_id: names.orphanSession,
        parent_session_id: names.missingParent,
        host: "test",
        pid: 12,
      });
      await api("POST", `/api/agents/${names.hidden}/hide`);
      await api("POST", `/api/agents/${names.paused}/pause`);

      // Kill removes the agent outright: no roster row and no card remain.
      await api("POST", "/api/agents/register", {
        agent_name: names.removed,
        session_id: names.removedSession,
        parent_session_id: names.orchSession,
        host: "test",
        pid: 13,
      });
      await claim(names.removed, names.removedSession, 1);
      await api("POST", `/api/agents/${names.removed}/kill`);

      for (const neighbor of [`crumb-${stamp}`, `zesty-${stamp}`]) {
        await api("POST", "/api/agents/register", { agent_name: neighbor, session_id: `ses_${neighbor}` });
      }
      return { project: project.key };
    },
    { stamp, names },
  );

  const cardInfo = () =>
    page.$$eval(".agent-card", (els) =>
      els.map((el) => {
        const r = el.getBoundingClientRect();
        return {
          name: el.getAttribute("data-agent"),
          hidden: el.getAttribute("data-hidden") === "true",
          paused: el.classList.contains("paused"),
          pausedBadge: el.querySelector(".paused-badge")?.textContent?.trim() ?? null,
          claims: Number(el.getAttribute("data-claims") || 0),
          x: Math.round(r.x),
          y: Math.round(r.y),
          width: Math.round(r.width),
          height: Math.round(r.height),
          tiles: el.querySelectorAll(".tile").length,
          tilesInCard: [...el.querySelectorAll(".tile")].every((t) => {
            const tr = t.getBoundingClientRect();
            return tr.x >= r.x - 1 && tr.x + tr.width <= r.x + r.width + 1;
          }),
          parent: el.getAttribute("data-parent") ?? "",
          role: el.getAttribute("data-role"),
          relation: el.querySelector(".rel-link")?.textContent?.trim() ?? null,
          rawParent: el.querySelector(".rel-raw")?.textContent?.trim() ?? null,
          section: el.closest("[data-section]")?.getAttribute("data-section") ?? null,
          subs: el.querySelector(".subagent-badge")?.textContent?.trim() ?? null,
          unhide: !!el.querySelector(".unhide-card"),
        };
      }),
    );

  const refreshLive = async () => {
    for (const [agent, sid, parent] of [
      [names.orch, names.orchSession, undefined],
      [names.child, names.childSession, names.orchSession],
      [names.busy, names.busySession, names.orchSession],
      [names.orphan, names.orphanSession, names.missingParent],
      [names.hidden, names.hiddenSession, names.orchSession],
    ]) {
      const response = await context.request.post(`${base}/api/agents/register`, {
        data: { agent_name: agent, session_id: sid, parent_session_id: parent },
      });
      assert.ok(response.ok(), `refresh ${agent}: ${response.status()}`);
    }
  };

  for (const width of [1680, 1280, 640]) {
    await refreshLive();
    await page.setViewportSize({ width, height: 1000 });
    await page.reload();
    await page.getByRole("button", { name: "Agents" }).click();
    await page.waitForSelector(".agent-card");
    await page.waitForTimeout(200);

    const before = await cardInfo();
    const byName = Object.fromEntries(before.map((c) => [c.name, c]));
    const tall = byName[names.orch];
    assert.ok(tall, `${width}: tall orchestrator card is present`);
    assert.equal(tall.role, "orchestrator", `${width}: orchestrator card is tagged`);
    assert.equal(tall.tiles, 95, `${width}: orchestrator keeps its 95 claim tiles`);
    assert.ok(tall.tilesInCard, `${width}: claim tiles stay inside the card`);
    assert.equal(byName[names.child].claims, 0, `${width}: claimless child renders`);
    assert.equal(byName[names.child].parent, names.orch, `${width}: child links to orchestrator`);
    assert.equal(byName[names.child].role, "subagent", `${width}: child is tagged as a subagent`);
    assert.equal(byName[names.busy].parent, names.orch, `${width}: busy child links`);
    assert.equal(byName[names.orphan].parent, "", `${width}: unresolved parent is not a resolved link`);
    assert.match(byName[names.orphan].rawParent ?? "", new RegExp(names.missingParent), `${width}: unresolved parent keeps raw id`);
    assert.equal(byName[names.hidden], undefined, `${width}: hidden child is excluded by default`);
    assert.equal(byName[names.paused].parent, names.orch, `${width}: paused child keeps the link`);
    assert.equal(byName[names.paused].paused, true, `${width}: paused child renders as paused`);
    assert.equal(byName[names.paused].pausedBadge, "paused", `${width}: paused child has a paused badge`);
    assert.equal(byName[names.removed], undefined, `${width}: a killed agent is absent from the roster`);
    const roster = await context.request.get(`${base}/api/agents/roster`);
    assert.ok(roster.ok(), `${width}: roster request succeeds`);
    const rosterNames = (await roster.json()).map((entry) => entry.agent_name);
    assert.ok(!rosterNames.includes(names.removed), `${width}: a killed agent is absent from /api/agents/roster`);
    assert.equal(tall.subs, "3 live", `${width}: orchestrator counts live subagents`);

    const siblings = before.filter(
      (c) => c.section === tall.section && c.name !== names.orch,
    );
    const columns = new Set(siblings.map((c) => c.x)).size;
    assert.ok(columns >= (width === 640 ? 1 : 2), `${width}: subagents tile in ${columns} columns inside the section`);

    // BB-212: subagent cards carry no redundant jump link line. The
    // section header Focus button focuses the orchestrator and its tree.
    assert.equal(byName[names.child].relation, null, `${width}: subagent card has no redundant orchestrator jump link`);
    await page.locator(`[data-section="${tall.section}"] .group-head`).getByRole("button", { name: "Focus" }).click();
    await page.waitForTimeout(200);
    const focusedText = await page.locator(".wrap").innerText();
    const focused = await cardInfo();
    assert.match(focusedText, new RegExp(`Focused on\\s+${names.orch}`, "i"), `${width}: focus banner appears`);
    assert.ok(focused.some((c) => c.name === names.orch), `${width}: focused orchestrator remains visible`);
    assert.ok(!focused.some((c) => c.name.startsWith("crumb-")), `${width}: focus hides non-linked agents`);
    assert.ok(!focused.some((c) => c.name === names.hidden), `${width}: focus still respects hidden`);
    await page.getByRole("button", { name: "Clear", exact: true }).click();
    await page.waitForTimeout(150);

    // Revealing hidden keeps the relationship and offers Unhide.
    await page.getByRole("button", { name: /Show hidden/i }).click();
    await page.waitForTimeout(200);
    const revealed = await cardInfo();
    const hidden = revealed.find((c) => c.name === names.hidden);
    assert.ok(hidden?.hidden, `${width}: hidden child is revealed`);
    assert.equal(hidden?.parent, names.orch, `${width}: hidden child keeps the link`);
    assert.ok(hidden?.unhide, `${width}: hidden child has Unhide`);
    assert.ok(revealed.some((c) => c.name === names.orch), `${width}: hiding the child leaves the orchestrator`);

    // Order and chip are stable through a refresh and a heartbeat.
    await page.getByRole("button", { name: /Showing hidden/i }).click();
    await page.waitForTimeout(100);
    const order1 = (await cardInfo()).map((c) => c.name);
    const chip1 = (await cardInfo()).find((c) => c.name === names.child)?.parent;
    await page.evaluate(
      async ({ agent, sessionId, parent }) => {
        await fetch("/api/agents/register", {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ agent_name: agent, session_id: sessionId, parent_session_id: parent, note: "heartbeat" }),
        });
      },
      { agent: names.child, sessionId: names.childSession, parent: names.orchSession },
    );
    await page.getByRole("button", { name: "Refresh" }).click();
    await page.waitForTimeout(400);
    const order2 = (await cardInfo()).map((c) => c.name);
    const chip2 = (await cardInfo()).find((c) => c.name === names.child)?.parent;
    assert.deepEqual(order2, order1, `${width}: card order is stable across refresh and heartbeat`);
    assert.equal(chip2, chip1, `${width}: orchestrator link is stable`);
  }
  // Deep link from an agent's activity feed crosses rooms and must land on the
  // linked message, not on the newest one. The target is 60 messages from the
  // bottom, so a bottom-scroll override would push it out of view.
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.getByRole("button", { name: "Agents" }).click();
  await page.waitForSelector(".agent-card");
  const deepAgent = `deep-link-${stamp}`;
  await page.evaluate(
    async ({ deepAgent }) => {
      await fetch("/api/agents/register", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ agent_name: deepAgent, host: "test" }),
      });
    },
    { deepAgent },
  );
  const chatFixture = await page.evaluate(
    async ({ stamp, deepAgent }) => {
      const api = async (method, path, body) => {
        const response = await fetch(path, {
          method,
          headers: { "content-type": "application/json" },
          body: body === undefined ? undefined : JSON.stringify(body),
        });
        if (!response.ok) throw new Error(`${method} ${path}: ${response.status}`);
        return response.status === 204 ? undefined : response.json();
      };
      const roomA = await api("POST", "/api/chat/rooms", {
        name: `switch-from-${stamp}`,
        description: "deep-link fixture origin",
      });
      const roomB = await api("POST", "/api/chat/rooms", {
        name: `switch-to-${stamp}`,
        description: "deep-link fixture target",
      });
      const target = await api("POST", "/api/chat/messages", {
        agent_name: deepAgent,
        room: String(roomB.id),
        body: `linked message ${stamp}`,
      });
      for (let i = 0; i < 60; i++) {
        await api("POST", "/api/chat/messages", {
          room: String(roomB.id),
          body: `trailing message ${i} ${stamp}`,
        });
      }
      return { roomA, roomB, targetId: target.id };
    },
    { stamp, deepAgent },
  );

  // Start in a different room so the click has to switch rooms.
  await page.getByRole("button", { name: "Chat" }).click();
  await page.locator(".rooms button.room", { hasText: chatFixture.roomA.name }).click();
  await page.waitForSelector(`text=#${chatFixture.roomA.name}`);

  await page.getByRole("button", { name: "Agents" }).click();
  await page.waitForSelector(`[data-agent="${deepAgent}"]`);
  await page.locator(`[data-agent="${deepAgent}"]`).click();
  const chatLink = page.locator(".activity .elinks button.linklike", { hasText: "message" });
  await chatLink.waitFor({ state: "visible" });
  const chipLabels = (await page.locator(".activity .chip").allTextContents()).map((s) => s.trim());
  assert.ok(!chipLabels.includes("CI"), `ci_result chip is hidden until it has a source: ${chipLabels}`);
  assert.ok(chipLabels.includes("handoff"), `handoff chip is shown now that releases emit it: ${chipLabels}`);
  assert.ok(chipLabels.includes("paused"), `paused chip is shown: ${chipLabels}`);
  assert.ok(chipLabels.includes("removed"), `removed chip is shown: ${chipLabels}`);
  await chatLink.click();
  await page.waitForSelector(`text=#${chatFixture.roomB.name}`);
  await page.waitForSelector(`#bb-msg-${chatFixture.targetId}`);
  await page.waitForTimeout(900); // smooth scroll settle

  const deepLink = await page.evaluate(({ targetId }) => {
    const scroller = document.querySelector(".messages");
    const element = document.getElementById(`bb-msg-${targetId}`);
    const scrollerRect = scroller.getBoundingClientRect();
    const elementRect = element.getBoundingClientRect();
    return {
      visible: elementRect.top >= scrollerRect.top - 1 && elementRect.bottom <= scrollerRect.bottom + 1,
      atBottom:
        Math.abs(scroller.scrollTop + scroller.clientHeight - scroller.scrollHeight) < 4,
      scrollTop: Math.round(scroller.scrollTop),
    };
  }, chatFixture);
  assert.ok(deepLink.visible, `chat deep link should land on the linked message: ${JSON.stringify(deepLink)}`);
  assert.ok(!deepLink.atBottom, `chat deep link must not be overridden by the bottom scroll: ${JSON.stringify(deepLink)}`);

  console.log("agents orchestrator-link browser regressions: passed", fixture.project);
} finally {
  await browser.close();
}
