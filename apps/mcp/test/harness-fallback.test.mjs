// BB-271: the MCP works harness-agnostically, not only under OpenCode.
//
// These tests run the stdio MCP with no OpenCode metadata and no OpenCode
// plugin present, and prove the fallback identity chain:
//   request metadata -> BREADBOARD_SESSION_ID -> per-process generated id.
// The chat poller (not the plugin) is the delivery path in a generic harness.

import test, { after, before } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { LoggingMessageNotificationSchema } from "@modelcontextprotocol/sdk/types.js";
import {
  MCP_ARGS,
  MCP_COMMAND,
  cleanEnv,
  devLogin,
  mintToken,
  rest,
  sleep,
  startScratchServer,
} from "./support.mjs";

const call = (client, name, args = {}, meta) =>
  client.callTool({
    name,
    arguments: args,
    ...(meta === undefined ? {} : { _meta: meta }),
  });
const text = (result) => (result.content ?? []).map((item) => item.text ?? "").join("\n");

let scratch;
let ownerToken;
let friendToken;

before(async () => {
  scratch = await startScratchServer();
  const ownerCookie = await devLogin(scratch.base, "alice");
  const friendCookie = await devLogin(scratch.base, "bob");
  ownerToken = await mintToken(scratch.base, ownerCookie);
  friendToken = await mintToken(scratch.base, friendCookie);
});

after(async () => {
  await scratch?.stop();
});

/**
 * Spawn the stdio MCP as the friend with no OpenCode metadata, no OpenCode
 * plugin directory, and no inherited BREADBOARD_* environment.
 */
async function withStdio(extraEnv, run) {
  const configDir = mkdtempSync(join(tmpdir(), "bb271-harness-"));
  const transport = new StdioClientTransport({
    command: MCP_COMMAND,
    args: MCP_ARGS,
    env: cleanEnv({
      BREADBOARD_SERVER: scratch.base,
      BREADBOARD_TOKEN: friendToken,
      OPENCODE_SESSION_ID: "",
      XDG_CONFIG_HOME: configDir,
      ...extraEnv,
    }),
    stderr: "pipe",
  });
  const client = new Client({ name: "bb271-harness", version: "1.0.0" });
  try {
    await client.connect(transport);
    await run({ client });
  } finally {
    await client.close().catch(() => {});
    rmSync(configDir, { recursive: true, force: true });
  }
}

async function roster(token) {
  const res = await rest(scratch.base, token, "GET", "/api/agents/roster");
  assert.equal(res.status, 200, JSON.stringify(res.body));
  return res.body;
}

function agentEntry(entries, name) {
  return entries.find((entry) => entry.agent_name.toLowerCase() === name.toLowerCase());
}

test("a harness with no metadata gets a generated stable session, names, claims and receives a DM", async () => {
  // A project the friend can work in.
  const project = await rest(scratch.base, ownerToken, "POST", "/api/projects", {
    key: "HARNESS",
    name: "harness work",
  });
  assert.equal(project.status, 201, JSON.stringify(project.body));
  await rest(scratch.base, ownerToken, "POST", `/api/projects/${project.body.id}/shares`, {
    login: "bob",
    role: "editor",
  });
  const issue = await rest(scratch.base, ownerToken, "POST", "/api/issues", {
    project: "HARNESS",
    title: "claim from a generic harness",
  });
  assert.equal(issue.status, 201, JSON.stringify(issue.body));

  await withStdio({}, async ({ client }) => {
    const received = [];
    client.setNotificationHandler(LoggingMessageNotificationSchema, (notification) => {
      received.push(String(notification.params.data ?? ""));
    });

    // No _meta at all: registration must still work with the generated id.
    const named = await call(client, "name_agent", { agent_name: "harness-agent" });
    assert.notEqual(named.isError, true, text(named));

    const entries = await roster(friendToken);
    const entry = agentEntry(entries, "harness-agent");
    assert.ok(entry, "the agent should be registered");
    assert.match(entry.session_id, /^ses_[0-9a-f-]{36}$/, "a generated per-process session id");
    const generated = entry.session_id;

    const claimed = await call(client, "claim_issue", { key: issue.body.key });
    assert.notEqual(claimed.isError, true, text(claimed));
    assert.equal(JSON.parse(text(claimed)).agent_name, "harness-agent");

    // A second metadata-less call reuses the same process identity.
    const who = await call(client, "whoami");
    assert.notEqual(who.isError, true, text(who));
    const after = agentEntry(await roster(friendToken), "harness-agent");
    assert.equal(after.session_id, generated);

    // A DM from the owner reaches the agent through the poller, with no
    // OpenCode plugin involved.
    const dm = await rest(scratch.base, ownerToken, "POST", "/api/chat/dm", {
      with: "harness-agent",
    });
    assert.ok(dm.status === 200 || dm.status === 201, JSON.stringify(dm.body));
    const sent = await rest(scratch.base, ownerToken, "POST", "/api/chat/messages", {
      to: "harness-agent",
      body: "dm for the poller",
    });
    assert.equal(sent.status, 201, JSON.stringify(sent.body));

    const deadline = Date.now() + 20_000;
    while (!received.some((line) => line.includes("dm for the poller"))) {
      assert.ok(Date.now() < deadline, `poller did not deliver the DM; got: ${received.join(" | ")}`);
      await sleep(200);
    }
  });
});

test("a generic session_id metadata key is honoured", async () => {
  await withStdio({}, async ({ client }) => {
    const named = await call(
      client,
      "name_agent",
      { agent_name: "generic-meta-agent" },
      { session_id: "ses_generic_metadata" },
    );
    assert.notEqual(named.isError, true, text(named));
    const entry = agentEntry(await roster(friendToken), "generic-meta-agent");
    assert.equal(entry.session_id, "ses_generic_metadata");
  });
});

test("BREADBOARD_SESSION_ID wins over the generated process id", async () => {
  await withStdio({ BREADBOARD_SESSION_ID: "ses_pinned_env" }, async ({ client }) => {
    const named = await call(client, "name_agent", { agent_name: "pinned-agent" });
    assert.notEqual(named.isError, true, text(named));
    const entry = agentEntry(await roster(friendToken), "pinned-agent");
    assert.equal(entry.session_id, "ses_pinned_env");
  });
});
