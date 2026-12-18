// Regression tests for the BB-155 dispatch tools.
//
// The mock API records every request so the URL and body are asserted, not
// inferred from a successful response: dispatch_issue must forward the
// target agent and this session's own name as from_agent_name, refusals must
// surface the server reason verbatim, and clear/list must hit their routes.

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

function record(overrides = {}) {
  return {
    dispatch_id: 5,
    issue_id: 42,
    issue_key: "BB-155",
    agent_name: "crumb-target",
    note: "",
    status: "active",
    dispatched_by_login: "tester",
    dispatched_by_agent_name: "crumb boss",
    cleared_reason: null,
    created_at: "2026-12-18T00:00:00Z",
    updated_at: "2026-12-18T00:00:00Z",
    ...overrides,
  };
}

async function startMockApi() {
  const requests = [];
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => {
      const parsed = body ? JSON.parse(body) : null;
      requests.push({ method: req.method, url: req.url, body: parsed });
      if (req.url === "/api/agents/register") {
        return sendJson(res, 200, {
          agent_name: "crumb boss",
          alternatives: [],
          live: true,
          paused: false,
          session_id: "ses_test",
        });
      }
      if (req.method === "POST" && req.url === "/api/issues/BB-155/dispatch") {
        if (parsed?.agent_name === "crumb-paused") {
          return sendJson(res, 409, {
            error: "'crumb-paused' is paused and cannot receive dispatches; resume it first",
          });
        }
        return sendJson(res, 200, record({ agent_name: parsed.agent_name, note: parsed.note ?? "" }));
      }
      if (req.method === "POST" && req.url === "/api/issues/BB-155/dispatch/clear") {
        return sendJson(res, 200, record({ status: "cleared", cleared_reason: "unassigned" }));
      }
      if (req.method === "GET" && req.url.startsWith("/api/agents/")) {
        return sendJson(res, 200, [record()]);
      }
      return sendJson(res, 404, { error: "not found" });
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  return { server, requests, base: `http://127.0.0.1:${address.port}` };
}

async function withClient(run) {
  const api = await startMockApi();
  const configDir = mkdtempSync(join(tmpdir(), "dispatch-mcp-"));
  const env = {
    ...Object.fromEntries(Object.entries(process.env).filter((entry) => entry[1] !== undefined)),
    BREADBOARD_SERVER: api.base,
    BREADBOARD_TOKEN: "test-token",
    BREADBOARD_AGENT: "crumb boss",
    OPENCODE_SESSION_ID: "ses_test",
    XDG_CONFIG_HOME: configDir,
  };
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [SERVER],
    env,
    stderr: "ignore",
  });
  const client = new Client({ name: "dispatch-mcp-test", version: "1.0.0" });
  try {
    await client.connect(transport);
    await run({ client, api });
  } finally {
    await client.close().catch(() => {});
    await new Promise((resolve) => api.server.close(resolve));
  }
}

const text = (result) => result.content.map((item) => item.text ?? "").join("\n");

test("dispatch_issue forwards target, this session's name, and note", async () => {
  await withClient(async ({ client, api }) => {
    const result = await client.callTool({
      name: "dispatch_issue",
      arguments: { key: "BB-155", agent_name: "crumb-target", note: "start here" },
    });
    assert.notEqual(result.isError, true, text(result));
    const posts = api.requests.filter((r) => r.method === "POST" && r.url === "/api/issues/BB-155/dispatch");
    assert.equal(posts.length, 1);
    assert.equal(posts[0].body.agent_name, "crumb-target");
    assert.equal(posts[0].body.from_agent_name, "crumb boss", "dispatcher defaults to this session's configured name");
    assert.equal(posts[0].body.note, "start here");
    assert.match(text(result), /crumb-target/);
  });
});

test("a refused dispatch surfaces the server reason and writes nothing else", async () => {
  await withClient(async ({ client, api }) => {
    const result = await client.callTool({
      name: "dispatch_issue",
      arguments: { key: "BB-155", agent_name: "crumb-paused", from_agent_name: "crumb boss" },
    });
    assert.equal(result.isError, true);
    assert.match(text(result), /paused and cannot receive dispatches/);
    const posts = api.requests.filter((r) => r.method === "POST" && r.url.endsWith("/dispatch"));
    assert.equal(posts.length, 1, "only the refused dispatch attempt was sent");
  });
});

test("clear_dispatch and list_agent_dispatches hit their routes", async () => {
  await withClient(async ({ client, api }) => {
    const cleared = await client.callTool({
      name: "clear_dispatch",
      arguments: { key: "BB-155" },
    });
    assert.notEqual(cleared.isError, true, text(cleared));
    const clearPost = api.requests.find((r) => r.url === "/api/issues/BB-155/dispatch/clear");
    assert.ok(clearPost, "clear route called");
    assert.equal(clearPost.body.from_agent_name, "crumb boss");

    const listed = await client.callTool({
      name: "list_agent_dispatches",
      arguments: {},
    });
    assert.notEqual(listed.isError, true, text(listed));
    const get = api.requests.find((r) => r.method === "GET" && r.url.startsWith("/api/agents/"));
    assert.ok(get, "list route called");
    assert.match(get.url, /dispatches$/);
    assert.match(text(listed), /BB-155/);
  });
});
