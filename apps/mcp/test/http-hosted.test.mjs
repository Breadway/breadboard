// BB-271: hosted Streamable HTTP MCP with per-user bearer auth.
//
// These tests run the real breadboard server from a scratch SQLite database
// (dev login creates the users, the device flow mints their API tokens) and
// drive the built MCP over Streamable HTTP. The isolation test is the
// acceptance bar: two users call the same MCP process concurrently and every
// response must belong to the caller's own token.

import test, { after, before } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import {
  MCP_SERVER,
  cleanEnv,
  devLogin,
  mintToken,
  rest,
  sleep,
  startScratchServer,
  waitFor,
} from "./support.mjs";

/** Spawn the built MCP in HTTP mode on a free port. */
async function startMcpHttp(apiBase, extraEnv = {}) {
  const configDir = mkdtempSync(join(tmpdir(), "bb271-mcp-"));
  const child = spawn(
    process.execPath,
    [MCP_SERVER, "--http", "--host", "127.0.0.1", "--port", "0"],
    {
      env: cleanEnv({
        BREADBOARD_SERVER: apiBase,
        BREADBOARD_CHAT_POLLER: "0",
        XDG_CONFIG_HOME: configDir,
        ...extraEnv,
      }),
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  let stderr = "";
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  const port = await waitFor(() => {
    const match = /listening on http:\/\/127\.0\.0\.1:(\d+)/.exec(stderr);
    return match ? Number(match[1]) : undefined;
  }, 15_000, "MCP HTTP server").catch((error) => {
    child.kill("SIGKILL");
    throw new Error(`${error.message}\nMCP stderr:\n${stderr}`);
  });
  return {
    base: `http://127.0.0.1:${port}`,
    configDir,
    stderr: () => stderr,
    async stop() {
      if (child.exitCode === null) {
        child.kill("SIGTERM");
        await Promise.race([once(child, "exit"), sleep(5_000)]);
        if (child.exitCode === null) child.kill("SIGKILL");
      }
    },
  };
}

async function connectMcp(base, token) {
  const transport = new StreamableHTTPClientTransport(new URL(`${base}/mcp`), {
    requestInit: { headers: { authorization: `Bearer ${token}` } },
  });
  const client = new Client({ name: "bb271-test", version: "1.0.0" });
  await client.connect(transport);
  return client;
}

const call = (client, name, args = {}) => client.callTool({ name, arguments: args });
const text = (result) => (result.content ?? []).map((item) => item.text ?? "").join("\n");

/** Raw JSON-RPC POST, for tests that need to count requests exactly. */
function postMcp(base, token, body, headers = {}) {
  return fetch(`${base}/mcp`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
      ...(token === undefined ? {} : { authorization: `Bearer ${token}` }),
      ...headers,
    },
    body: JSON.stringify(body),
  });
}

const ping = (base, token, headers) =>
  postMcp(base, token, { jsonrpc: "2.0", id: 7, method: "ping" }, headers);

const initializeBody = {
  jsonrpc: "2.0",
  id: 1,
  method: "initialize",
  params: {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "bb271-raw", version: "1.0.0" },
  },
};

// --- fixtures -------------------------------------------------------------

let scratch;
let owner; // first account: instance owner
let friend; // second account: shared into one project only
let ownerToken;
let friendToken;

before(async () => {
  scratch = await startScratchServer();
  const ownerCookie = await devLogin(scratch.base, "alice");
  const friendCookie = await devLogin(scratch.base, "bob");
  ownerToken = await mintToken(scratch.base, ownerCookie);
  friendToken = await mintToken(scratch.base, friendCookie);
  const meOwner = await rest(scratch.base, ownerToken, "GET", "/api/me");
  const meFriend = await rest(scratch.base, friendToken, "GET", "/api/me");
  owner = meOwner.body;
  friend = meFriend.body;
  assert.equal(owner.is_owner, true);
  assert.equal(friend.is_owner, false);
});

after(async () => {
  await scratch?.stop();
});

// --- auth -----------------------------------------------------------------

test("HTTP MCP refuses missing and bad bearer tokens, even when the process has one", async () => {
  // BREADBOARD_TOKEN is set to a valid owner token: HTTP mode must ignore it.
  const mcp = await startMcpHttp(scratch.base, { BREADBOARD_TOKEN: ownerToken });
  try {
    const post = (headers, body = initializeBody) =>
      fetch(`${mcp.base}/mcp`, {
        method: "POST",
        headers: { "content-type": "application/json", accept: "application/json, text/event-stream", ...headers },
        body: JSON.stringify(body),
      });

    const missing = await post({});
    assert.equal(missing.status, 401);
    assert.match(missing.headers.get("www-authenticate") ?? "", /^Bearer/);
    assert.doesNotMatch(await missing.text(), new RegExp(ownerToken));

    const bad = await post({ authorization: "Bearer not-a-real-token" });
    assert.equal(bad.status, 401);
    assert.match(bad.headers.get("www-authenticate") ?? "", /^Bearer/);

    const wrongScheme = await post({ authorization: `Basic ${ownerToken}` });
    assert.equal(wrongScheme.status, 401);

    const good = await post({ authorization: `Bearer ${ownerToken}` });
    assert.equal(good.status, 200);
    const payload = await good.json();
    assert.equal(payload.result?.serverInfo?.name, "breadboard");

    const health = await fetch(`${mcp.base}/healthz`);
    assert.equal(health.status, 200);
    assert.deepEqual(await health.json(), { status: "ok", transport: "streamable-http" });

    assert.ok(!mcp.stderr().includes(ownerToken), "the token must never appear in MCP logs");
  } finally {
    await mcp.stop();
  }
});

// --- isolation ------------------------------------------------------------

test("concurrent requests from two users never cross identities", async () => {
  // This test wants all 30 calls in flight at once, so it raises the caps it
  // is not testing (the per-user cap has its own test).
  const mcp = await startMcpHttp(scratch.base, {
    BREADBOARD_MCP_MAX_CONCURRENT: "64",
    BREADBOARD_MCP_MAX_CONCURRENT_PER_USER: "40",
  });
  const ownerClient = await connectMcp(mcp.base, ownerToken);
  const friendClient = await connectMcp(mcp.base, friendToken);
  try {
    // Warm both identities first so the race is on the request path, not on
    // first registration.
    await call(ownerClient, "whoami");
    await call(friendClient, "whoami");

    const calls = [];
    for (let i = 0; i < 15; i++) {
      calls.push(call(ownerClient, "whoami").then((result) => ({ expected: "alice", result })));
      calls.push(call(friendClient, "whoami").then((result) => ({ expected: "bob", result })));
    }
    const results = await Promise.all(calls);
    for (const { expected, result } of results) {
      assert.notEqual(result.isError, true, text(result));
      const payload = JSON.parse(text(result));
      assert.equal(payload.user.login, expected, "a response must belong to its own caller");
      assert.equal(payload.user.is_owner, expected === "alice");
    }

    // Agent identities are keyed by user plus session: both users register
    // without a session id and must still get separate names.
    const ownerAgents = await call(ownerClient, "list_agents");
    assert.notEqual(ownerAgents.isError, true, text(ownerAgents));
  } finally {
    await ownerClient.close().catch(() => {});
    await friendClient.close().catch(() => {});
    await mcp.stop();
  }
});

test("a shared project is visible to the friend and an unshared one is not", async () => {
  const mcp = await startMcpHttp(scratch.base);
  const ownerClient = await connectMcp(mcp.base, ownerToken);
  const friendClient = await connectMcp(mcp.base, friendToken);
  try {
    const shared = await rest(scratch.base, ownerToken, "POST", "/api/projects", {
      key: "SHARED",
      name: "shared with friend",
    });
    assert.equal(shared.status, 201, JSON.stringify(shared.body));
    const privateProject = await rest(scratch.base, ownerToken, "POST", "/api/projects", {
      key: "PRIVATE",
      name: "owner only",
    });
    assert.equal(privateProject.status, 201, JSON.stringify(privateProject.body));
    const share = await rest(scratch.base, ownerToken, "POST", `/api/projects/${shared.body.id}/shares`, {
      login: "bob",
      role: "editor",
    });
    assert.equal(share.status, 201, JSON.stringify(share.body));

    const sharedIssue = await rest(scratch.base, ownerToken, "POST", "/api/issues", {
      project: "SHARED",
      title: "visible to bob",
    });
    assert.equal(sharedIssue.status, 201, JSON.stringify(sharedIssue.body));
    const privateIssue = await rest(scratch.base, ownerToken, "POST", "/api/issues", {
      project: "PRIVATE",
      title: "owner only issue",
    });
    assert.equal(privateIssue.status, 201, JSON.stringify(privateIssue.body));

    const projects = await call(friendClient, "list_projects");
    assert.notEqual(projects.isError, true, text(projects));
    const keys = JSON.parse(text(projects)).map((project) => project.key);
    assert.ok(keys.includes("SHARED"), `friend should see SHARED, got ${keys.join(",")}`);
    assert.ok(!keys.includes("PRIVATE"), `friend must not see PRIVATE, got ${keys.join(",")}`);

    const visible = await call(friendClient, "get_issue", { key: sharedIssue.body.key });
    assert.notEqual(visible.isError, true, text(visible));
    assert.equal(JSON.parse(text(visible)).title, "visible to bob");

    const hidden = await call(friendClient, "get_issue", { key: privateIssue.body.key });
    assert.equal(hidden.isError, true, "an unshared issue must not be readable");
    assert.doesNotMatch(text(hidden), /owner only issue/);

    // Editor on the shared project can write there, and only there.
    const canWrite = await call(friendClient, "create_issue", { project: "SHARED", title: "from bob" });
    assert.notEqual(canWrite.isError, true, text(canWrite));
    const cannotWrite = await call(friendClient, "create_issue", { project: "PRIVATE", title: "nope" });
    assert.equal(cannotWrite.isError, true);
  } finally {
    await ownerClient.close().catch(() => {});
    await friendClient.close().catch(() => {});
    await mcp.stop();
  }
});

test("identity is keyed by user plus session, and HTTP writes no host-wide agent.json", async () => {
  const mcp = await startMcpHttp(scratch.base);
  const ownerClient = await connectMcp(mcp.base, ownerToken);
  const friendClient = await connectMcp(mcp.base, friendToken);
  try {
    // Same session id from two users. The owner names the shared session; the
    // friend's attempt must be a clear conflict naming it, never a silent
    // reuse or a rename of the owner's identity (a map keyed by session alone
    // would try to rename the owner's agent and fail with a bare "not found").
    const shared = { _meta: { "ai.opencode/sessionID": "ses_shared" } };
    const namedOwner = await ownerClient.callTool(
      { name: "name_agent", arguments: { agent_name: "alice-agent" }, ...shared },
    );
    assert.notEqual(namedOwner.isError, true, text(namedOwner));

    const stolen = await friendClient.callTool(
      { name: "name_agent", arguments: { agent_name: "bob-agent" }, ...shared },
    );
    assert.equal(stolen.isError, true);
    assert.match(text(stolen), /already registered/i, text(stolen));
    assert.match(text(stolen), /alice-agent/, text(stolen));

    // Distinct sessions per user name and claim independently. The owner
    // shares one project so the friend has something he may actually claim.
    const project = await rest(scratch.base, ownerToken, "POST", "/api/projects", {
      key: "IDENT",
      name: "identity",
    });
    assert.equal(project.status, 201, JSON.stringify(project.body));
    await rest(scratch.base, ownerToken, "POST", `/api/projects/${project.body.id}/shares`, {
      login: "bob",
      role: "editor",
    });
    const issue = await rest(scratch.base, ownerToken, "POST", "/api/issues", {
      project: "IDENT",
      title: "claim me",
    });
    assert.equal(issue.status, 201, JSON.stringify(issue.body));

    const namedFriend = await friendClient.callTool({
      name: "name_agent",
      arguments: { agent_name: "bob-agent" },
      _meta: { "ai.opencode/sessionID": "ses_bob" },
    });
    assert.notEqual(namedFriend.isError, true, text(namedFriend));
    const claimed = await friendClient.callTool({
      name: "claim_issue",
      arguments: { key: issue.body.key },
      _meta: { "ai.opencode/sessionID": "ses_bob" },
    });
    assert.notEqual(claimed.isError, true, text(claimed));
    assert.equal(JSON.parse(text(claimed)).agent_name, "bob-agent");

    assert.equal(
      existsSync(join(mcp.configDir, "breadboard", "agent.json")),
      false,
      "HTTP mode must not write the host-wide agent.json",
    );
  } finally {
    await ownerClient.close().catch(() => {});
    await friendClient.close().catch(() => {});
    await mcp.stop();
    rmSync(mcp.configDir, { recursive: true, force: true });
  }
});

// --- operator surface -----------------------------------------------------

test("operator-only tools are hidden from the friend and kept for the owner", async () => {
  const mcp = await startMcpHttp(scratch.base);
  const ownerClient = await connectMcp(mcp.base, ownerToken);
  const friendClient = await connectMcp(mcp.base, friendToken);
  const operatorTools = [
    "create_approval_ask",
    "revise_approval_ask",
    "comment_on_approval",
    "withdraw_approval",
    "get_approval",
    "list_my_approvals",
    "propose_maintenance_window",
    "list_maintenance_windows",
  ];
  try {
    const friendTools = (await friendClient.listTools()).tools.map((tool) => tool.name);
    const ownerTools = (await ownerClient.listTools()).tools.map((tool) => tool.name);
    for (const name of operatorTools) {
      assert.ok(!friendTools.includes(name), `${name} must be hidden from a non-owner`);
      assert.ok(ownerTools.includes(name), `${name} must stay available to the owner`);
    }
    // Ordinary project work stays available to the friend.
    for (const name of ["list_issues", "claim_issue", "chat_send", "list_projects"]) {
      assert.ok(friendTools.includes(name), `${name} must be available to the friend`);
    }

    const refused = await call(friendClient, "create_approval_ask", { title: "should not exist" });
    assert.equal(refused.isError, true);

    const windows = await call(ownerClient, "list_maintenance_windows", {});
    assert.notEqual(windows.isError, true, text(windows));
  } finally {
    await ownerClient.close().catch(() => {});
    await friendClient.close().catch(() => {});
    await mcp.stop();
  }
});

// --- abuse controls -------------------------------------------------------

test("per-token rate limit returns 429 without leaking the token", async () => {
  const mcp = await startMcpHttp(scratch.base, {
    BREADBOARD_MCP_RATE_PER_MIN: "6",
    BREADBOARD_MCP_RATE_BURST: "3",
  });
  try {
    const ping = (token) =>
      fetch(`${mcp.base}/mcp`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          accept: "application/json, text/event-stream",
          authorization: `Bearer ${token}`,
        },
        body: JSON.stringify({ jsonrpc: "2.0", id: 7, method: "ping" }),
      });

    const statuses = [];
    for (let i = 0; i < 5; i++) statuses.push((await ping(ownerToken)).status);
    assert.deepEqual(statuses.slice(0, 3), [200, 200, 200]);
    assert.deepEqual(statuses.slice(3), [429, 429]);

    const limited = await ping(ownerToken);
    assert.equal(limited.status, 429);
    // At 6 requests/minute one token refills in 10 seconds.
    assert.equal(limited.headers.get("retry-after"), "10");
    assert.ok(!(await limited.text()).includes(ownerToken));

    // The limit is per token: another user still has a full bucket.
    assert.equal((await ping(friendToken)).status, 200);
    assert.ok(!mcp.stderr().includes(ownerToken));
  } finally {
    await mcp.stop();
  }
});

test("oversized request bodies are refused with 413", async () => {
  const mcp = await startMcpHttp(scratch.base, { BREADBOARD_MCP_MAX_BODY_BYTES: "1024" });
  try {
    const res = await fetch(`${mcp.base}/mcp`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        authorization: `Bearer ${ownerToken}`,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "ping", padding: "x".repeat(2048) }),
    });
    assert.equal(res.status, 413);
  } finally {
    await mcp.stop();
  }
});

test("rotating bogus tokens cannot bypass the auth-attempt limiter", async () => {
  const mcp = await startMcpHttp(scratch.base, {
    BREADBOARD_MCP_AUTH_ATTEMPTS_PER_MIN: "2",
    BREADBOARD_MCP_AUTH_ATTEMPTS_BURST: "2",
    BREADBOARD_MCP_AUTH_CACHE_MS: "0",
    BREADBOARD_MCP_NEGATIVE_CACHE_MS: "0",
    BREADBOARD_MCP_SOURCE_ATTEMPTS_PER_MIN: "1000",
    BREADBOARD_MCP_SOURCE_ATTEMPTS_BURST: "1000",
  });
  try {
    const statuses = [];
    for (let i = 0; i < 3; i++) statuses.push((await ping(mcp.base, `made-up-token-${i}`)).status);
    assert.deepEqual(statuses, [401, 401, 429], "a fresh token per request must not reset the limiter");
    const limited = await ping(mcp.base, "made-up-token-3");
    assert.equal(limited.status, 429);
    assert.ok(Number(limited.headers.get("retry-after")) >= 1);
  } finally {
    await mcp.stop();
  }
});

test("the auth-attempt limiter can key on the forwarded source address", async () => {
  const mcp = await startMcpHttp(scratch.base, {
    BREADBOARD_MCP_TRUST_PROXY: "1",
    BREADBOARD_MCP_SOURCE_ATTEMPTS_PER_MIN: "1",
    BREADBOARD_MCP_SOURCE_ATTEMPTS_BURST: "1",
    BREADBOARD_MCP_AUTH_ATTEMPTS_PER_MIN: "1000",
    BREADBOARD_MCP_AUTH_ATTEMPTS_BURST: "1000",
    BREADBOARD_MCP_AUTH_CACHE_MS: "0",
    BREADBOARD_MCP_NEGATIVE_CACHE_MS: "0",
  });
  try {
    const from = (ip, token) => ping(mcp.base, token, { "x-forwarded-for": ip });
    assert.equal((await from("10.0.0.1", "bogus-a")).status, 401);
    assert.equal((await from("10.0.0.1", "bogus-b")).status, 429, "same source is capped");
    assert.equal((await from("10.0.0.2", "bogus-c")).status, 401, "another source is unaffected");
  } finally {
    await mcp.stop();
  }
});

test("per-user concurrency leaves slots for other users", async () => {
  const mcp = await startMcpHttp(scratch.base, {
    BREADBOARD_MCP_MAX_CONCURRENT: "4",
    BREADBOARD_MCP_MAX_CONCURRENT_PER_USER: "1",
    BREADBOARD_MCP_HTTP_MAX_WAIT_MS: "2000",
  });
  const ownerClient = await connectMcp(mcp.base, ownerToken);
  try {
    const waiting = call(ownerClient, "chat_wait", { room: "lobby", timeout: 2 });
    await sleep(300);
    const sameUser = await ping(mcp.base, ownerToken);
    assert.equal(sameUser.status, 503, "one user cannot hold a second slot");
    const otherUser = await ping(mcp.base, friendToken);
    assert.equal(otherUser.status, 200, "another user is not starved");
    const waited = await waiting;
    assert.notEqual(waited.isError, true, text(waited));
  } finally {
    await ownerClient.close().catch(() => {});
    await mcp.stop();
  }
});

test("chat_wait is bounded in HTTP mode and can be re-issued", async () => {
  const mcp = await startMcpHttp(scratch.base, { BREADBOARD_MCP_HTTP_MAX_WAIT_MS: "1000" });
  const client = await connectMcp(mcp.base, ownerToken);
  try {
    const started = Date.now();
    const result = await call(client, "chat_wait", { room: "lobby", timeout: "inf" });
    const elapsed = Date.now() - started;
    assert.notEqual(result.isError, true, text(result));
    assert.equal(JSON.parse(text(result)).timed_out, true);
    assert.ok(elapsed < 10_000, `an infinite wait must be capped, took ${elapsed}ms`);
  } finally {
    await client.close().catch(() => {});
    await mcp.stop();
  }
});

// --- stdio stays the default ----------------------------------------------

test("stdio mode still works with a single configured token", async () => {
  const configDir = mkdtempSync(join(tmpdir(), "bb271-stdio-"));
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [MCP_SERVER],
    env: cleanEnv({
      BREADBOARD_SERVER: scratch.base,
      BREADBOARD_TOKEN: ownerToken,
      BREADBOARD_CHAT_POLLER: "0",
      XDG_CONFIG_HOME: configDir,
    }),
    stderr: "pipe",
  });
  const client = new Client({ name: "bb271-stdio", version: "1.0.0" });
  try {
    await client.connect(transport);
    const who = await call(client, "whoami");
    assert.notEqual(who.isError, true, text(who));
    assert.equal(JSON.parse(text(who)).user.login, "alice");
  } finally {
    await client.close().catch(() => {});
    rmSync(configDir, { recursive: true, force: true });
  }
});
