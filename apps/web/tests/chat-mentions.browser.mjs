import assert from "node:assert/strict";
import { chromium } from "playwright";

// Browser regression for BB-207: the mention autocomplete is fitted to the
// composer instead of spanning it, ranked candidates surface the agent most
// likely wanted (here the orchestrator, ahead of its numbered children),
// a truncated list says how many matches exist, and a hyphen segment query
// such as "@scribe" finds "sourdough-scribe".
//
// Run against a scratch server:
//
//   BREADBOARD_TEST_URL=http://127.0.0.1:7294 \
//   node apps/web/tests/chat-mentions.browser.mjs
//
// Without a session cookie it uses /auth/dev-login. The fixture registers
// its own agents, so it is safe on a scratch database.

const base = (process.env.BREADBOARD_TEST_URL ?? "http://127.0.0.1:7294").replace(/\/$/, "");
const session = process.env.BREADBOARD_TEST_SESSION;

const browser = await chromium.launch({
  headless: true,
  args: ["--no-sandbox"],
  ...(process.env.BREADBOARD_CHROME_PATH ? { executablePath: process.env.BREADBOARD_CHROME_PATH } : {}),
});

try {
  const context = await browser.newContext({ viewport: { width: 1680, height: 1000 } });
  if (session) await context.addCookies([{ name: "bb_session", value: session, url: base }]);
  const page = await context.newPage();

  if (!session) {
    const login = await page.request.post(`${base}/auth/dev-login`, {
      data: { login: `mentions-${Date.now().toString().slice(-6)}` },
    });
    assert.ok(login.ok(), `/auth/dev-login: ${login.status()} ${await login.text()}`);
  }

  const stamp = Date.now().toString().slice(-6);
  const scribe = `sourdough-scribe-${stamp}`;
  const children = Array.from({ length: 12 }, (_, i) => `sourdough-child-${String(i + 1).padStart(2, "0")}-${stamp}`);

  await page.goto(base);
  await page.evaluate(
    async ({ scribe, children }) => {
      const api = async (method, path, body) => {
        const response = await fetch(path, {
          method,
          headers: { "content-type": "application/json" },
          body: body === undefined ? undefined : JSON.stringify(body),
        });
        if (!response.ok) throw new Error(`${method} ${path}: ${response.status} ${await response.text()}`);
        return response.status === 204 ? undefined : response.json();
      };
      const scribeSession = `ses_scribe_${scribe}`;
      await api("POST", "/api/agents/register", {
        agent_name: scribe,
        session_id: scribeSession,
        host: "test",
        pid: 42,
      });
      for (const child of children) {
        await api("POST", "/api/agents/register", {
          agent_name: child,
          session_id: `ses_${child}`,
          parent_session_id: scribeSession,
          host: "test",
          pid: 43,
        });
      }
    },
    { scribe, children },
  );

  const roster = await (await context.request.get(`${base}/api/agents/roster`)).json();
  const childRow = roster.find((entry) => entry.agent_name === children[0]);
  assert.equal(childRow?.orchestrator, scribe, "fixture: children resolve their orchestrator to the scribe");

  await page.goto(`${base}/chat`);
  const composer = page.locator(".composer textarea.field");
  await composer.waitFor({ state: "visible" });
  await composer.click();
  await page.keyboard.type("@so");
  await page.locator(".mentions button").first().waitFor({ state: "visible" });

  const labels = await page.locator(".mentions .mat").evaluateAll((els) =>
    els.map((el) => el.textContent?.trim()),
  );
  assert.equal(labels[0], `@${scribe}`, `the orchestrator ranks first for "@so", got ${labels[0]}`);

  const panel = await page.locator(".mentions").boundingBox();
  const field = await composer.boundingBox();
  assert.ok(panel, "the mentions panel has a box");
  assert.ok(panel.width <= 380, `the mentions panel is fitted, not full width (${Math.round(panel.width)}px)`);
  assert.ok(field.width > panel.width + 200, "the composer column is wider than the panel it hosts");

  const footer = await page.locator(".mention-more").innerText();
  assert.match(footer, /13 matches/, `the panel reports the full match count (${footer})`);
  assert.match(footer, /keep typing/i, "the panel says how to reach the hidden matches");

  // A hyphen segment query reaches the orchestrator without the full prefix.
  await composer.fill("");
  await page.keyboard.type("@scribe");
  await page.locator(".mentions button").first().waitFor({ state: "visible" });
  // The suffixed fixture name means the segment is "scribe-<stamp>", which
  // still starts with what was typed.
  const segmentLabel = await page.locator(".mentions .mat").first().innerText();
  assert.match(segmentLabel, /^@sourdough-scribe-/, `segment query finds the scribe (${segmentLabel})`);

  console.log("chat-mentions: orchestrator first, fitted panel, match count, segment match");
} finally {
  await browser.close();
}
