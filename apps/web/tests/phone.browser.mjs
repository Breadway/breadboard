import assert from "node:assert/strict";
import { chromium } from "playwright";

// Every page on a phone (BB-416), as the owner and as a member: nothing
// scrolls sideways or sits off screen, controls are big enough to tap, people
// have names, and chat works by touch. Also covers agent details, menus, the
// new issue window with the phone on its side, and a touch tablet.
//
// Run against a scratch server with BREADBOARD_DEV_LOGIN=1 and an empty
// database, so the first login is the instance owner:
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 node apps/web/tests/phone.browser.mjs

const base = (process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7290").replace(/\/$/, "");
const shots = process.env.BREADBOARD_TEST_SHOTS;
const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
  ...(process.env.BREADBOARD_CHROME_PATH ? { executablePath: process.env.BREADBOARD_CHROME_PATH } : {}),
});

async function person(login) {
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
    reducedMotion: "reduce",
  });
  const res = await context.request.post(`${base}/auth/dev-login`, { data: { login } });
  assert.ok(res.ok(), `dev login for ${login}: ${res.status()}`);
  const call = async (method, path, data) => {
    const r = await context.request.fetch(`${base}${path}`, { method, data });
    assert.ok(r.ok(), `${method} ${path}: ${r.status()} ${await r.text()}`);
    return r.status() === 204 ? null : r.json();
  };
  return { login, context, call };
}

async function check(page, where, touch = true) {
  const found = await page.evaluate((touch) => {
    // Content inside a sideways scroller, such as board columns, may overflow.
    const scrolls = (el) => {
      for (let p = el.parentElement; p; p = p.parentElement) {
        if (/(auto|scroll)/.test(getComputedStyle(p).overflowX) && p.scrollWidth > p.clientWidth) return true;
      }
      return false;
    };
    const off = [];
    const small = [];
    const lopsided = [];
    for (const el of document.querySelectorAll("button, select, input, textarea")) {
      const r = el.getBoundingClientRect();
      if (!r.width || !r.height || el.type === "checkbox" || el.type === "radio" || el.type === "file") continue;
      const name = (el.ariaLabel || el.innerText || el.placeholder || el.className).trim().slice(0, 40);
      if ((r.right > innerWidth + 1 || r.left < -1) && !scrolls(el)) off.push(name);
      // A lone symbol such as + sits in the middle of its button (BB-434).
      if (/^[+×−–-]$/.test(el.textContent.trim())) {
        const range = document.createRange();
        range.selectNodeContents(el);
        const g = range.getBoundingClientRect();
        const dx = g.x + g.width / 2 - (r.x + r.width / 2);
        const dy = g.y + g.height / 2 - (r.y + r.height / 2);
        if (Math.abs(dx) > 1 || Math.abs(dy) > 1.5) lopsided.push(`${name} ${dx.toFixed(1)},${dy.toFixed(1)}`);
      }
      if (!touch) continue;
      // Message actions stay inline and extend their tap area with ::after.
      if (el.matches(".msgdel")) continue;
      if (r.height < 39.5 || r.width < 30) small.push(`${name} ${Math.round(r.width)}x${Math.round(r.height)}`);
    }
    return { sideways: document.documentElement.scrollWidth - innerWidth, off, small, lopsided };
  }, touch);
  assert.ok(found.sideways <= 0, `${where}: the page scrolls sideways by ${found.sideways}px`);
  assert.deepEqual(found.off, [], `${where}: off screen`);
  assert.deepEqual(found.small, [], `${where}: too small to tap`);
  assert.deepEqual(found.lopsided, [], `${where}: symbol off center`);
}

try {
  const owner = await person("owner");
  assert.equal((await owner.call("GET", "/api/me")).is_owner, true, "run this on an empty scratch database");
  const sam = await person("sam");
  const project = await owner.call("POST", "/api/projects", { key: "BOS", name: "Bread OS" });
  await owner.call("POST", `/api/projects/${project.id}/shares`, { login: "sam", role: "editor" });
  const issue = await owner.call("POST", "/api/issues", {
    title: "With an external monitor, the display settings that were chosen are ignored",
    project: "BOS",
    body: "```\nmonitors.apply('default') -- one long line that must scroll inside its own box, not the page\n```",
    priority: "high",
    labels: ["bug", "display"],
  });
  await owner.call("POST", `/api/issues/${issue.key}/claim`, {
    agent_name: "crumb baron",
    mode: "exclusive",
    session_id: "ses_phone",
  });
  await owner.call("POST", "/api/chat/messages", {
    room: "bos",
    body: `Welcome @sam ${"averylongwordwithoutspaces".repeat(6)}`,
  });

  for (const [who, width] of [[owner, 390], [sam, 390], [owner, 320], [sam, 320]]) {
    const at = `${who.login} at ${width}px`;
    const page = await who.context.newPage();
    await page.setViewportSize({ width, height: 844 });
    const errors = [];
    page.on("pageerror", (e) => errors.push(e.message));
    const shot = async (name) => {
      if (shots) await page.screenshot({ path: `${shots}/${who.login}-${width}-${name}.png` });
    };
    await page.goto(base);

    const views = ["Board", "Reviews", "Agents", "Chat", "Inbox"];
    if (who === owner) views.push("Approvals");
    for (const view of views) {
      await page.locator(".tabbar button", { hasText: view }).tap();
      await page.locator(".top h1", { hasText: view }).waitFor();
      await page.waitForTimeout(300);
      await check(page, `${at}, ${view}`);
      await shot(view);
    }

    await page.getByRole("button", { name: "Settings", exact: true }).first().tap();
    for (const section of await page.locator(".stabs button").allInnerTexts()) {
      await page.locator(".stabs button", { hasText: section }).first().tap();
      await page.waitForTimeout(150);
      await check(page, `${at}, Settings ${section}`);
    }
    if (who === owner) {
      await page.locator(".stabs button", { hasText: "Projects" }).tap();
      await page.getByRole("button", { name: "Share", exact: true }).tap();
      await page.locator(".share-modal").waitFor();
      await check(page, `${at}, Share`);
      await shot("Share");
      await page.locator(".share-modal").getByLabel("Close").tap();
    }

    await page.locator(".tabbar button", { hasText: "Chat" }).tap();
    await page.locator(".room", { hasText: "bos" }).tap();
    await page.locator(".mhead h2", { hasText: "#bos" }).waitFor();
    const text = `Hello from ${at}`;
    await page.locator(".composer textarea").fill(text);
    await page.locator(".composer .primary").tap();
    await page.locator(".messages").getByText(text).waitFor();
    await check(page, `${at}, open chat`);
    await shot("open-chat");
    await page.getByLabel("Back to rooms").tap();
    await page.locator(".room", { hasText: "bos" }).waitFor();

    await page.goto(`${base}/#${issue.key}`);
    await page.locator(".dtabs").waitFor();
    await page.locator(".prop-chip", { hasText: "owner" }).waitFor();
    assert.equal(await page.getByText(/User #\d/).count(), 0, `${at}: people have names`);
    await page.waitForTimeout(300);
    await check(page, `${at}, issue`);
    await shot("issue");
    await page.locator(".prop-chip", { hasText: "owner" }).tap();
    await page.locator(".menu").waitFor();
    await page.waitForTimeout(200);
    const menu = await page.locator(".menu").boundingBox();
    assert.ok(menu.x >= 0 && menu.x + menu.width <= width, `${at}: the assignee menu stays on screen`);

    if (who === owner) {
      await page.goto(base);
      await page.locator(".tabbar button", { hasText: "Agents" }).tap();
      await page.locator(".agent-card", { hasText: "crumb baron" }).tap();
      await page.locator(".modal").waitFor();
      await page.waitForTimeout(400);
      await check(page, `${at}, agent details`);
      await shot("agent");
      const release = page.locator(".modal").getByRole("button", { name: "Release", exact: true }).first();
      await release.scrollIntoViewIfNeeded();
      const box = await release.boundingBox();
      assert.ok(box && box.y >= 0 && box.y + box.height <= 844, `${at}: Release can be scrolled into view`);
      const hit = await release.evaluate((el) => {
        const r = el.getBoundingClientRect();
        return el.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
      });
      assert.ok(hit, `${at}: Release is not covered`);
      await shot("agent-release");
    }
    assert.deepEqual(errors, [], at);
    await page.close();
  }

  const side = await owner.context.newPage();
  await side.setViewportSize({ width: 932, height: 430 });
  await side.goto(base);
  await side.getByRole("button", { name: /New issue/ }).first().tap();
  await side.getByLabel("Search or create").last().fill("Wide phone issue");
  await side.locator(".toks .opts").tap();
  await side.locator(".options").waitFor();
  await side.waitForTimeout(300);
  await check(side, "phone on its side, new issue");
  const pal = await side.locator(".pal").boundingBox();
  assert.ok(pal.y >= 0 && pal.y + pal.height <= 430, "the new issue window fits a phone on its side");
  const create = side.locator(".pal .it", { hasText: "Wide phone issue" });
  await create.scrollIntoViewIfNeeded();
  if (shots) await side.screenshot({ path: `${shots}/landscape-new-issue.png` });
  await create.tap();
  await side.locator(".pal").waitFor({ state: "detached" });
  await side.getByText("Wide phone issue").first().waitFor({ state: "attached" });
  await side.close();

  const tablet = await sam.context.newPage();
  await tablet.setViewportSize({ width: 1024, height: 768 });
  await tablet.goto(`${base}/chat`);
  await tablet.locator(".room", { hasText: "bos" }).tap();
  const mine = tablet.locator(".msg", { hasText: "Hello from sam" }).first().locator(".msgdel");
  await mine.waitFor();
  assert.equal(await mine.evaluate((el) => getComputedStyle(el).opacity), "1", "delete is visible on a touch tablet");
  await tablet.close();

  const desktop = await browser.newContext({ viewport: { width: 1440, height: 900 }, reducedMotion: "reduce" });
  await desktop.request.post(`${base}/auth/dev-login`, { data: { login: "owner" } });
  const wide = await desktop.newPage();
  await wide.goto(`${base}/chat`);
  await wide.locator(".room", { hasText: "bos" }).click();
  await wide.locator(".composer .attach").waitFor();
  await wide.waitForTimeout(300);
  if (shots) await wide.screenshot({ path: `${shots}/desktop-chat.png` });
  await check(wide, "chat on a desktop", false);
  await desktop.close();
  console.log("phone: every page passed for the owner and a member at 390px and 320px");
} finally {
  await browser.close();
}
