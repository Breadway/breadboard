import assert from "node:assert/strict";
import { chromium } from "playwright";

// Two people on one board (BB-388): a second user sees a project appear when
// it is shared, new cards and DMs without a reload, and the project leave
// again when the share is removed.
//
// Run against a scratch server with BREADBOARD_DEV_LOGIN=1 and an empty
// database, so the first login is the instance owner:
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 \
//   node apps/web/tests/live-updates.browser.mjs

const base = (process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7290").replace(/\/$/, "");
const shots = process.env.BREADBOARD_TEST_SHOTS;
// Well under the 30 second fallback poll, so only the stream can pass this.
const LIVE = 6_000;

const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
  ...(process.env.BREADBOARD_CHROME_PATH ? { executablePath: process.env.BREADBOARD_CHROME_PATH } : {}),
});

async function person(login, viewport) {
  const context = await browser.newContext({ viewport, reducedMotion: "reduce" });
  const res = await context.request.post(`${base}/auth/dev-login`, { data: { login } });
  assert.ok(res.ok(), `dev login for ${login}: ${res.status()}`);
  const call = async (method, path, data) => {
    const r = await context.request.fetch(`${base}${path}`, { method, data });
    assert.ok(r.ok(), `${method} ${path}: ${r.status()} ${await r.text()}`);
    return r.status() === 204 ? null : r.json();
  };
  return { context, call, me: await call("GET", "/api/me") };
}

try {
  const owner = await person("owner", { width: 1280, height: 900 });
  assert.equal(owner.me.is_owner, true, "run this on an empty scratch database");
  const project = await owner.call("POST", "/api/projects", { key: "BOS", name: "Bread OS" });
  await owner.call("POST", "/api/projects", { key: "HIDE", name: "Hidden work" });

  for (const [login, viewport] of [
    ["sam", { width: 1280, height: 900 }],
    ["kim", { width: 390, height: 844 }],
  ]) {
    const friend = await person(login, viewport);
    const page = await friend.context.newPage();
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    const stream = page.waitForResponse((r) => r.url().endsWith("/events"));
    await page.goto(base);
    assert.equal((await stream).status(), 200, "the stream opens for a non-owner");

    const title = `Fix the printer for ${login}`;
    await owner.call("POST", "/api/issues", { title: `Secret from ${login}`, project: "HIDE" });
    await owner.call("POST", `/api/projects/${project.id}/shares`, { login, role: "editor" });
    await owner.call("POST", "/api/issues", { title, project: "BOS" });
    await page.getByText(title).first().waitFor({ state: "attached", timeout: LIVE });
    if (shots) await page.screenshot({ path: `${shots}/live-${login}-board.png` });

    const dm = await owner.call("POST", "/api/chat/dm", { with: login });
    await page.goto(`${base}/chat?dm=owner`);
    await page.locator(".chat .composer textarea").waitFor();
    const text = `Live hello ${login}`;
    await page.waitForTimeout(500);
    await owner.call("POST", "/api/chat/messages", { room: String(dm.id), body: text });
    await page.locator(".messages").getByText(text).waitFor({ timeout: LIVE });
    if (shots) await page.screenshot({ path: `${shots}/live-${login}-chat.png` });

    await page.goto(base);
    await page.getByText(title).first().waitFor({ state: "attached" });
    await owner.call("DELETE", `/api/projects/${project.id}/shares/${friend.me.id}`);
    await page.getByText(title).first().waitFor({ state: "detached", timeout: LIVE });
    assert.equal(await page.getByText("Secret from").count(), 0, "private work never shows");
    assert.deepEqual(errors, []);
    await friend.context.close();
  }
  console.log("live updates: passed for a second user at desktop and phone width");
} finally {
  await browser.close();
}
