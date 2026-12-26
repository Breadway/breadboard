import assert from "node:assert/strict";
import { chromium } from "playwright";

// Regression check for the exclude side of the filter: picking a value in
// Exclude mode removes its issues from the board and from every column count,
// and the chip can be removed to bring them back.
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 \
//   BREADBOARD_TEST_SESSION=<bb_session cookie> \
//   node apps/web/tests/filter-exclusions.browser.mjs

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
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));
  await page.goto(base);

  const stamp = Date.now().toString().slice(-6);
  const fixture = await page.evaluate(async ({ stamp }) => {
    const headers = { "content-type": "application/json" };
    const api = async (method, path, body) => {
      const response = await fetch(path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
      if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${await response.text()}`);
      return response.status === 204 ? undefined : response.json();
    };
    const a = await api("POST", "/api/projects", { key: `FA${stamp}`, name: `Filter A ${stamp}` });
    const b = await api("POST", "/api/projects", { key: `FB${stamp}`, name: `Filter B ${stamp}` });
    const ai = await api("POST", "/api/issues", { title: `Alpha issue ${stamp}`, project: a.key });
    const bi = await api("POST", "/api/issues", { title: `Beta issue ${stamp}`, project: b.key });
    return { a, b, ai, bi };
  }, { stamp });

  await page.reload();
  const card = (text) => page.locator(".card .title", { hasText: text });
  const backlogCount = async () => Number(await page.locator('section[aria-label="Backlog"] .ct').innerText());
  const openFilter = async () => {
    if (await page.locator(".panel").count() === 0) await page.getByRole("button", { name: /^Filter/ }).click();
  };

  await page.waitForFunction((t) => [...document.querySelectorAll(".card .title")].some((e) => e.textContent?.includes(t)), fixture.ai.title);
  assert.equal(await card(fixture.ai.title).count(), 1, "fixture A is on the board");
  assert.equal(await card(fixture.bi.title).count(), 1, "fixture B is on the board");
  const countBefore = await backlogCount();

  // Exclude project A.
  await openFilter();
  await page.locator(".panel .option", { hasText: fixture.a.key }).getByRole("button", { name: /^Exclude / }).click();
  await page.waitForTimeout(200);
  assert.equal(await card(fixture.ai.title).count(), 0, "excluded project's issue leaves the board");
  assert.equal(await card(fixture.bi.title).count(), 1, "other project's issue stays");
  assert.equal(await backlogCount(), countBefore - 1, "the column count drops with the exclusion");
  assert.equal(await page.locator(".chip", { hasText: `not Filter A ${stamp}` }).count(), 1, "an exclusion chip is shown");
  await page.locator(".panel .primary", { hasText: "Show" }).click();

  // Remove the exclusion chip.
  await page.locator(".chip", { hasText: `not Filter A ${stamp}` }).click();
  await page.waitForTimeout(150);
  assert.equal(await card(fixture.ai.title).count(), 1, "removing the chip restores the issue");
  assert.equal(await backlogCount(), countBefore, "the count is restored");

  // Including still narrows, and clear all resets both sides.
  await openFilter();
  await page.locator(".panel .option", { hasText: fixture.b.key }).getByRole("button", { name: /^Include / }).click();
  await page.waitForTimeout(200);
  assert.equal(await card(fixture.bi.title).count(), 1, "include keeps the picked project");
  assert.equal(await card(fixture.ai.title).count(), 0, "include still narrows to the pick");
  await page.locator(".panel .primary", { hasText: "Show" }).click();
  await page.locator(".filterrow .clear-all").click();
  await page.waitForTimeout(200);
  assert.equal(await card(fixture.ai.title).count(), 1, "clear all restores A");
  assert.equal(await card(fixture.bi.title).count(), 1, "clear all restores B");

  assert.deepEqual(errors, [], "no page errors");
  console.log("filter-exclusions: all assertions passed");
  await page.screenshot({ path: "/tmp/opencode/filter-exclusions.png" });
} finally {
  await browser.close();
}
