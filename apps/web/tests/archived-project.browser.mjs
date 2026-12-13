import assert from "node:assert/strict";
import { chromium } from "playwright";

// Regression check: archiving a project removes it from the board and the
// sidebar without deleting its issues, and unarchiving brings it back.
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 \
//   BREADBOARD_TEST_SESSION=<bb_session cookie> \
//   node apps/web/tests/archived-project.browser.mjs
//
// The fixture creates its own projects and issues, so it is safe on a scratch
// database and does not depend on the production board.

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
  const fixture = await page.evaluate(async ({ stamp }) => {
    const headers = { "content-type": "application/json" };
    const api = async (method, path, body) => {
      const response = await fetch(path, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${await response.text()}`);
      return response.status === 204 ? undefined : response.json();
    };
    const archived = await api("POST", "/api/projects", { key: `AR${stamp}`, name: `Archived ${stamp}` });
    const kept = await api("POST", "/api/projects", { key: `KP${stamp}`, name: `Kept ${stamp}` });
    const archivedIssue = await api("POST", "/api/issues", { title: `Archived issue ${stamp}`, project: archived.key });
    const keptIssue = await api("POST", "/api/issues", { title: `Kept issue ${stamp}`, project: kept.key });
    return { archived, kept, archivedIssue, keptIssue };
  }, { stamp });

  // The fixture was created over the API from inside the running page; a
  // reload makes the SPA pick up the new projects as well as the issues.
  await page.reload();

  const cardTitle = (text) => page.locator(".card .title", { hasText: text });
  const waitForCard = (text) =>
    page.waitForFunction(
      (t) => [...document.querySelectorAll(".card .title")].some((el) => el.textContent?.includes(t)),
      text,
    );

  const waitForSidebar = (name) =>
    page.waitForFunction((n) => document.querySelector(".side")?.innerText.includes(n), name);

  await waitForCard(fixture.archivedIssue.title);
  await waitForSidebar(fixture.archived.name);
  assert.equal(await cardTitle(fixture.archivedIssue.title).count(), 1, "archived project issue starts on the board");
  assert.equal(await cardTitle(fixture.keptIssue.title).count(), 1, "kept project issue starts on the board");
  assert.ok((await page.locator(".side").innerText()).includes(fixture.archived.name), "archived project starts in the sidebar");

  const setArchived = (id, archived) =>
    page.evaluate(
      async ({ id, archived }) => {
        const response = await fetch(`/api/projects/${id}`, {
          method: "PATCH",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ archived }),
        });
        if (!response.ok) throw new Error(`archive ${id}: ${response.status} ${await response.text()}`);
      },
      { id, archived },
    );

  await setArchived(fixture.archived.id, true);
  await page.reload();
  await waitForCard(fixture.keptIssue.title);
  await waitForSidebar(fixture.kept.name);

  assert.equal(await cardTitle(fixture.archivedIssue.title).count(), 0, "archived project issue leaves the board");
  assert.equal(await cardTitle(fixture.keptIssue.title).count(), 1, "kept project issue stays on the board");
  const sidebarAfter = await page.locator(".side").innerText();
  assert.ok(!sidebarAfter.includes(fixture.archived.name), "archived project leaves the sidebar");
  assert.ok(sidebarAfter.includes(fixture.kept.name), "kept project stays in the sidebar");

  const stillThere = await page.evaluate(async (key) => {
    const response = await fetch(`/api/issues/${key}`);
    return response.ok;
  }, fixture.archivedIssue.key);
  assert.ok(stillThere, "archiving a project does not delete its issues");

  await setArchived(fixture.archived.id, false);
  await page.reload();
  await waitForCard(fixture.archivedIssue.title);
  await waitForSidebar(fixture.archived.name);
  assert.equal(await cardTitle(fixture.archivedIssue.title).count(), 1, "unarchiving restores the issue");
  assert.ok((await page.locator(".side").innerText()).includes(fixture.archived.name), "unarchiving restores the sidebar entry");

  console.log("archived-project: all assertions passed");
  await page.screenshot({ path: "/tmp/opencode/archived-project.png" });
} finally {
  await browser.close();
}
