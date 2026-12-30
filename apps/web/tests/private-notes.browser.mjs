import assert from "node:assert/strict";
import { chromium } from "playwright";

// Private notes show to people who can edit the project, and as plain text.
// Run it like live-updates.browser.mjs, on an empty scratch database.

const base = (process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7290").replace(/\/$/, "");
const shots = process.env.BREADBOARD_TEST_SHOTS;
const NOTE = "2026-12-31 00:16, 0.3.1\nNotes: It closed while I typed. <img src=x onerror=alert(1)> **bold**\npanic: index 5 out of range";

const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
  ...(process.env.BREADBOARD_CHROME_PATH ? { executablePath: process.env.BREADBOARD_CHROME_PATH } : {}),
});

async function person(login) {
  const context = await browser.newContext({ viewport: { width: 1280, height: 900 }, reducedMotion: "reduce" });
  const res = await context.request.post(`${base}/auth/dev-login`, { data: { login } });
  assert.ok(res.ok(), `dev login for ${login}: ${res.status()}`);
  const call = async (method, path, data) => {
    const r = await context.request.fetch(`${base}${path}`, { method, data });
    assert.ok(r.ok(), `${method} ${path}: ${r.status()} ${await r.text()}`);
    return r.status() === 204 ? null : r.json();
  };
  return { context, call };
}

try {
  const owner = await person("owner");
  const project = await owner.call("POST", "/api/projects", { key: "CLIP", name: "breadclip" });
  const body = "**What it is:** a crash in `clip`.";
  const issue = await owner.call("POST", "/api/issues", { title: "[breadbug] crash in clip::sync::run", body, project: "CLIP" });
  const other = await owner.call("POST", "/api/issues", { title: "Nothing private", project: "CLIP" });
  await owner.call("PUT", `/api/issues/${issue.key}/private`, { body: NOTE });
  const viewer = await person("viewer");
  await owner.call("POST", `/api/projects/${project.id}/shares`, { login: "viewer", role: "viewer" });

  for (const [who, sees] of [[owner, true], [viewer, false]]) {
    const page = await who.context.newPage();
    await page.goto(`${base}/#${issue.key}`);
    await page.getByText("What it is:").waitFor();
    await page.waitForLoadState("networkidle").catch(() => {});
    const notes = page.getByRole("region", { name: "Private notes" });
    if (sees) {
      await notes.waitFor();
      assert.equal(await notes.locator("pre").textContent(), NOTE);
      assert.equal(await notes.locator("img, strong").count(), 0, "it is not rendered");
      if (shots) await page.screenshot({ path: `${shots}/private-notes.png` });
      await page.goto(`${base}/#${other.key}`);
      await page.getByRole("textbox", { name: "Title" }).waitFor();
    }
    assert.equal(await notes.count(), 0);
    await page.close();
  }
  console.log("private notes: ok");
} finally {
  await browser.close();
}
