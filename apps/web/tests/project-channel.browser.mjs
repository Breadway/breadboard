import assert from "node:assert/strict";
import { chromium } from "playwright";

// Two people in a project's channel (BB-389): the member finds it without
// being told where it is, both see messages live, `@` only suggests people on
// the project, and the channel leaves with the share.
//
// Run against a scratch server with BREADBOARD_DEV_LOGIN=1 and an empty
// database, so the first login is the instance owner:
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 \
//   node apps/web/tests/project-channel.browser.mjs

const base = (process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7290").replace(/\/$/, "");
const shots = process.env.BREADBOARD_TEST_SHOTS;
// Well under the 30 second fallback poll, so only the live stream can pass.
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
  const errors = [];
  const open = async () => {
    const page = await context.newPage();
    page.on("pageerror", (e) => errors.push(e.message));
    const stream = page.waitForResponse((r) => r.url().endsWith("/events"));
    await page.goto(`${base}/chat`);
    await stream;
    return page;
  };
  return { context, call, open, errors, me: await call("GET", "/api/me") };
}

const channel = (page) => page.locator('.room[data-kind="room"]', { hasText: "bos" });

try {
  const owner = await person("owner", { width: 1280, height: 900 });
  assert.equal(owner.me.is_owner, true, "run this on an empty scratch database");
  await person("stranger", { width: 1280, height: 900 });
  const project = await owner.call("POST", "/api/projects", { key: "BOS", name: "Bread OS" });

  for (const [login, viewport] of [
    ["SamRivers", { width: 1280, height: 900 }],
    ["kim", { width: 390, height: 844 }],
  ]) {
    const friend = await person(login, viewport);
    const theirs = await friend.open();
    assert.equal(await channel(theirs).count(), 0, "no channel before sharing");
    await owner.call("POST", `/api/projects/${project.id}/shares`, { login, role: "editor" });
    const back = theirs.getByLabel("Back to rooms");
    if (await back.isVisible().catch(() => false)) await back.click();
    await channel(theirs).waitFor({ timeout: LIVE });
    await channel(theirs).click();
    await theirs.locator(".mhead h2", { hasText: "#bos" }).waitFor();
    assert.equal(await theirs.locator(".mhead .danger, .mhead .compact").count(), 0, "no owner tools for members");

    const mine = await owner.open();
    await channel(mine).click();
    const box = theirs.locator(".composer textarea");
    await box.fill(`Hi from ${login}`);
    await theirs.locator(".composer .primary").click();
    await mine.locator(".messages").getByText(`Hi from ${login}`).waitFor({ timeout: LIVE });
    await owner.call("POST", "/api/chat/messages", { room: "bos", body: `Welcome ${login}` });
    await theirs.locator(".messages").getByText(`Welcome ${login}`).waitFor({ timeout: LIVE });

    const row = (text) => theirs.locator(".msg", { hasText: text });
    assert.equal(await row(`Hi from ${login}`).locator(".msgdel").count(), 1, "you can delete your own message");
    assert.equal(await row(`Welcome ${login}`).locator(".msgdel").count(), 0, "but not someone else's");

    await box.pressSequentially("@");
    const list = theirs.locator(".mentions");
    await list.getByText("@owner").waitFor();
    assert.equal(await list.getByText("@stranger").count(), 0, "outsiders are not suggested");
    if (shots) await theirs.screenshot({ path: `${shots}/channel-${login}.png` });
    await box.fill("");

    // Usernames can have capitals, and typing in lowercase must still find them (BB-431).
    const ownerBox = mine.locator(".composer textarea");
    for (const typed of [login.slice(0, 3).toLowerCase(), login.slice(0, 3).toUpperCase()]) {
      await ownerBox.fill("");
      await ownerBox.pressSequentially(`@${typed}`);
      await mine.locator(".mentions").getByText(`@${login}`, { exact: true }).click();
      assert.equal(await ownerBox.inputValue(), `@${login} `, "the username keeps its own capitals");
    }
    await ownerBox.fill("");

    await owner.call("DELETE", `/api/projects/${project.id}/shares/${friend.me.id}`);
    await theirs.locator(".messages").getByText(`Welcome ${login}`).waitFor({ state: "detached", timeout: LIVE });
    await channel(theirs).waitFor({ state: "detached", timeout: LIVE });
    assert.deepEqual([...friend.errors, ...owner.errors], []);
    await mine.close();
    await friend.context.close();
  }
  console.log("project channel: passed for two people at desktop and phone width");
} finally {
  await browser.close();
}
