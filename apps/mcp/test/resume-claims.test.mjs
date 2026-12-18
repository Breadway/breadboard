// resume_claims under lock contention (BB-122).
//
// A resume burst replays every owned claim while other agents' keepalives
// are firing, so heartbeats serialize on the server's single SQLite writer
// and contention answers 503 "database is busy; retry the request". One
// attempt per claim turned that transient into a permanently stale claim
// (failed claims got no keepalive). resume_claims must retry transient
// failures with backoff, fail fast on definitive answers (409), and report
// only the claims that truly could not be resumed.

import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";

const SERVER = fileURLToPath(new URL("../dist/index.js", import.meta.url));

function sendJson(res, status, body) {
  res.writeHead(status, { "content-type": "application/json" });
  res.end(JSON.stringify(body));
}

function claimRow(key) {
  return {
    id: 1,
    issue_id: 1,
    key,
    issue_title: "resume retry",
    issue_status: "doing",
    claimed_by: 1,
    claimed_by_login: "tester",
    agent_name: "resuming-agent",
    message: null,
    mode: "exclusive",
    session_id: "ses_old",
    state: "implementing",
    note: null,
    branch: null,
    worktree: null,
    repo: null,
    pr_url: null,
    pr_number: null,
    head_sha: null,
    board_status: "doing",
    claimed_at: "2026-11-07T00:00:00Z",
    updated_at: "2026-11-07T00:00:00Z",
    last_heartbeat: "2026-11-07T00:00:00Z",
  };
}

async function startMockApi() {
  const attempts = new Map(); // issue key -> heartbeat PUT count
  const server = createServer((req, res) => {
    let raw = "";
    req.on("data", (chunk) => (raw += chunk));
    req.on("end", () => {
      const body = raw ? JSON.parse(raw) : null;

      if (req.method === "POST" && req.url === "/api/agents/register") {
        return sendJson(res, 200, {
          agent_name: "resuming-agent",
          alternatives: [],
          live: true,
          paused: false,
          session_id: body?.session_id ?? null,
        });
      }
      if (req.method === "GET" && req.url === "/api/me") {
        return sendJson(res, 200, { id: 1, login: "tester", display_name: "Tester" });
      }
      if (req.method === "GET" && req.url === "/api/agents") {
        return sendJson(res, 200, [claimRow("BB-9"), claimRow("BB-10"), claimRow("BB-11")]);
      }
      if (req.method === "PUT" && req.url.startsWith("/api/issues/")) {
        const key = decodeURIComponent(req.url.split("/")[3]);
        const count = (attempts.get(key) ?? 0) + 1;
        attempts.set(key, count);
        if (key === "BB-11") {
          // Definitive: a session mismatch will not heal by retrying.
          return sendJson(res, 409, { error: "session_id does not match the active claim" });
        }
        if (key === "BB-10" || count <= 2) {
          return sendJson(res, 503, { error: "database is busy; retry the request" });
        }
        return sendJson(res, 200, claimRow(key));
      }
      if (req.method === "GET" && /^\/api\/issues\/[^/]+$/.test(req.url)) {
        const key = decodeURIComponent(req.url.split("/")[3]);
        return sendJson(res, 200, { key, last_handoff: null });
      }
      return sendJson(res, 404, { error: "not found" });
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  return { server, attempts, base: `http://127.0.0.1:${address.port}` };
}

test("resume_claims retries transient heartbeat failures and fails fast on 409", async () => {
  const mock = await startMockApi();
  const configDir = mkdtempSync(join(tmpdir(), "bb122-resume-"));
  const env = {
    ...Object.fromEntries(
      Object.entries(process.env).filter((entry) => entry[1] !== undefined),
    ),
    BREADBOARD_SERVER: mock.base,
    BREADBOARD_TOKEN: "test-token",
    BREADBOARD_CHAT_POLLER: "0",
    XDG_CONFIG_HOME: configDir,
  };
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [SERVER],
    env,
    stderr: "ignore",
  });
  const client = new Client({ name: "bb122-test", version: "1.0.0" });
  try {
    await client.connect(transport);
    const result = await client.callTool({
      name: "resume_claims",
      arguments: { agent_name: "resuming-agent" },
      _meta: { "ai.opencode/sessionID": "ses_resume_client" },
    });
    assert.notEqual(result.isError, true, JSON.stringify(result));
    const text = result.content.map((item) => item.text ?? "").join("\n");
    const parsed = JSON.parse(text);

    assert.deepEqual(
      parsed.resumed.map((r) => r.key),
      ["BB-9"],
      "the twice-busy claim resumes after retries",
    );
    assert.deepEqual(parsed.failed, ["BB-10", "BB-11"]);
    assert.equal(mock.attempts.get("BB-9"), 3, "BB-9: two 503s then success");
    assert.equal(mock.attempts.get("BB-10"), 4, "BB-10: initial attempt plus three retries");
    assert.equal(mock.attempts.get("BB-11"), 1, "BB-11: 409 fails fast");
  } finally {
    await client.close().catch(() => {});
    await new Promise((resolve) => mock.server.close(resolve));
  }
});
