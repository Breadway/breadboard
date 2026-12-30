import assert from "node:assert/strict";
import { chromium } from "playwright";

// An invite from start to finish (BB-390): the owner makes a link in Settings,
// someone who has never signed in opens it, signs in and lands in the project.
// Used and cancelled links explain themselves. Runs at desktop and phone size.
//
// Run against a scratch server with BREADBOARD_DEV_LOGIN=1 and an empty
// database, so the first login is the instance owner:
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7290 node apps/web/tests/invite.browser.mjs

const base = (process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7290").replace(/\/$/, "");
const shots = process.env.BREADBOARD_TEST_SHOTS;
const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
  ...(process.env.BREADBOARD_CHROME_PATH ? { executablePath: process.env.BREADBOARD_CHROME_PATH } : {}),
});

const PHONE = { viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true };
const SMALL = { viewport: { width: 320, height: 640 }, isMobile: true, hasTouch: true };
const DESKTOP = { viewport: { width: 1280, height: 900 } };
const errors = [];
const requests = [];

async function open(options, login) {
  const context = await browser.newContext({ ...options, reducedMotion: "reduce" });
  if (login) {
    const res = await context.request.post(`${base}/auth/dev-login`, { data: { login } });
    assert.ok(res.ok(), `dev login for ${login}: ${res.status()}`);
  }
  const page = await context.newPage();
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("request", (r) => requests.push(r.url(), r.headers().referer ?? ""));
  return page;
}

async function fits(page, where) {
  await page.evaluate(() => document.fonts.ready);
  await page.waitForTimeout(250);
  const found = await page.evaluate(() => {
    // The share window covers a page whose own tabs scroll sideways.
    const root = document.querySelector(".share-modal") ?? document;
    const seen = [...root.querySelectorAll("button, a.btn, input, select")].filter((el) => el.getBoundingClientRect().height);
    const name = (el) => el.ariaLabel || el.innerText || el.className;
    const box = (el) => el.getBoundingClientRect();
    return {
      sideways: document.documentElement.scrollWidth - innerWidth,
      off: seen.filter((el) => box(el).right > innerWidth + 1 || box(el).left < -1).map(name),
      small: matchMedia("(pointer: coarse)").matches ? seen.filter((el) => box(el).height < 39.5).map(name) : [],
    };
  });
  assert.deepEqual(found, { sideways: found.sideways <= 0 ? found.sideways : 0, off: [], small: [] }, where);
}

const shot = async (page, name) => {
  if (shots) await page.screenshot({ path: `${shots}/invite-${name}.png` });
};

try {
  for (const [size, options, person] of [["desktop", DESKTOP, "sam"], ["phone", PHONE, "kim"], ["small", SMALL, "lee"]]) {
    const owner = await open(options, "owner");
    if (size === "desktop") {
      const res = await owner.context().request.post(`${base}/api/projects`, { data: { key: "BOS", name: "Bread OS" } });
      assert.ok(res.ok(), "run this on an empty scratch database");
    }
    const share = async () => {
      await owner.goto(`${base}/settings`);
      await owner.locator(".stabs button", { hasText: "Projects" }).click();
      await owner.getByRole("button", { name: "Share", exact: true }).click();
      await owner.getByRole("button", { name: "Create link" }).waitFor();
    };
    const make = async () => {
      await owner.getByRole("button", { name: "Create link" }).click();
      const url = await owner.getByLabel("Invite link", { exact: true }).inputValue();
      assert.match(url, /\/invite#[0-9a-f]{64}$/);
      return url;
    };
    await share();
    const url = await make();
    await fits(owner, `${size}: the share window`);
    await shot(owner, `${size}-share`);

    // Someone who has never been here.
    const guest = await open(options);
    await guest.goto(url);
    await guest.getByRole("heading", { name: "owner invited you to Bread OS" }).waitFor();
    assert.equal(new URL(guest.url()).hash, "", "the secret leaves the address bar");
    await fits(guest, `${size}: the invite page`);
    await shot(guest, `${size}-page`);
    await guest.getByLabel("Dev login name").fill(person);
    await guest.getByRole("button", { name: "Dev sign in" }).click();
    await guest.getByRole("button", { name: `Join as ${person}` }).waitFor();
    const members = async () => {
      const list = await (await owner.context().request.get(`${base}/api/projects`)).json();
      const shares = await owner.context().request.get(`${base}/api/projects/${list[0].id}/shares`);
      return (await shares.json()).map((m) => m.login);
    };
    assert.ok(!(await members()).includes(person), "signing in does not join by itself");
    await guest.getByRole("button", { name: `Join as ${person}` }).click();
    await guest.getByText("You're on Bread OS").waitFor();
    assert.equal(new URL(guest.url()).pathname, "/");
    const chat = size === "desktop" ? ".side .nav" : ".tabbar button";
    await guest.locator(chat, { hasText: "Chat" }).click();
    await guest.locator(".room", { hasText: "bos" }).waitFor();
    assert.equal(await guest.evaluate(() => sessionStorage.length), 0, "nothing is left behind");
    await shot(guest, `${size}-joined`);

    // Opening your own link again leads to the project.
    await guest.goto(url);
    await guest.getByRole("heading", { name: "You're already on Bread OS" }).waitFor();
    await guest.getByRole("button", { name: "Open Bread OS" }).click();
    await guest.locator(chat, { hasText: "Chat" }).waitFor();

    // The same link for someone else.
    const late = await open(options);
    await late.goto(url);
    await late.getByText("already been used").waitFor();
    await fits(late, `${size}: a used link`);
    await shot(late, `${size}-used`);
    await late.getByRole("button", { name: "Go to breadboard" }).click();
    await late.getByRole("heading", { name: "breadboard" }).waitFor();

    // A cancelled link, opened by someone already signed in.
    await share();
    await owner.locator(".share-row", { hasText: `@${person}` }).waitFor();
    const cancelled = await make();
    const signedIn = await open(options, `other-${size}`);
    await signedIn.goto(cancelled);
    await signedIn.getByRole("button", { name: `Join as other-${size}` }).waitFor();
    await fits(signedIn, `${size}: joining while signed in`);
    await owner.getByRole("button", { name: "Cancel link" }).click();
    await owner.getByRole("button", { name: "Cancel link" }).waitFor({ state: "detached" });
    await signedIn.getByRole("button", { name: `Join as other-${size}` }).click();
    await signedIn.getByText("was cancelled").waitFor();

    // Switching account keeps the invite.
    const last = await make();
    await signedIn.goto("about:blank");
    await signedIn.goto(last);
    await signedIn.getByRole("button", { name: "Use a different account" }).click();
    await signedIn.getByLabel("Dev login name").fill(`second-${size}`);
    await signedIn.getByRole("button", { name: "Dev sign in" }).click();
    await signedIn.getByRole("button", { name: `Join as second-${size}` }).click();
    await signedIn.getByText("You're on Bread OS").waitFor();
    const me = await (await signedIn.context().request.get(`${base}/api/me`)).json();
    assert.equal(me.login, `second-${size}`);

    // The owner cancels a link that was used a moment ago.
    await owner.getByRole("button", { name: "Cancel link" }).click();
    await owner.locator(".invite-new .err").waitFor();
    assert.equal(await owner.getByLabel("Invite link", { exact: true }).count(), 0, "a dead link is not left to copy");
    await owner.locator(".share-row", { hasText: `@second-${size}` }).waitFor();

    // An abandoned sign-in must not add whoever signs in later in that tab.
    const spare = await make();
    const tab = await open(options);
    await tab.goto(spare);
    await tab.getByLabel("Dev login name").waitFor();
    await tab.goto(base);
    await tab.context().request.post(`${base}/auth/dev-login`, { data: { login: `later-${size}` } });
    await tab.goto(`${base}/invite`);
    await tab.getByRole("button", { name: `Join as later-${size}` }).waitFor();
    await tab.waitForTimeout(500);
    assert.ok(!(await members()).includes(`later-${size}`), "nobody joins without pressing Join");

    // The invite shows, and its secret leaves the address bar, while sign-in is
    // slow or the rest of breadboard is failing.
    for (const [what, block] of [
      ["slow", (r) => setTimeout(() => void r.continue().catch(() => {}), 4000)],
      ["failing", (r) => r.abort()],
    ]) {
      const page = await open(options);
      await page.route("**/api/me", block);
      await page.goto(spare);
      await page.getByRole("heading", { name: "owner invited you to Bread OS" }).waitFor({ timeout: 3000 });
      assert.equal(new URL(page.url()).hash, "", `${what}: the secret leaves the address bar`);
      if (what === "failing") {
        await page.getByText("Your invite is still here").waitFor();
        await page.unroute("**/api/me");
        await page.getByRole("button", { name: "Try again" }).click();
      }
      await page.getByRole("button", { name: "Dev sign in" }).waitFor();
      await page.context().close();
    }
    await tab.context().close();
    await owner.getByRole("button", { name: "Cancel link" }).click();
    await owner.getByRole("button", { name: "Cancel link" }).waitFor({ state: "detached" });

    for (const secret of [url, cancelled, last, spare].map((u) => u.split("#")[1])) {
      assert.ok(!requests.some((r) => r.includes(secret)), "the secret is never in a requested address");
    }
    for (const page of [owner, guest, late, signedIn]) await page.context().close();
  }
  assert.deepEqual(errors, []);
  console.log("invite: passed from link to project at desktop, phone and small phone size");
} finally {
  await browser.close();
}
