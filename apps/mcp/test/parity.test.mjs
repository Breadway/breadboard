// Differential test: drive every tool through the TypeScript server and the one
// named by BREADBOARD_MCP_BIN, and require the same REST requests and results.

import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { MCP_SERVER, cleanEnv } from "./support.mjs";

const claim = (key, extra) => ({
  key,
  agent_name: "probe",
  claimed_by: 1,
  mode: "exclusive",
  state: "implementing",
  ...extra,
});

function respond(method, path, body) {
  if (path === "/api/agents/register") {
    return [200, { agent_name: body.agent_name ?? "probe", alternatives: ["crumb", "loaf"] }];
  }
  if (path.includes("MISSING")) return [404, { error: "issue not found" }];
  if (path.includes("DENIED")) return [401, { error: "bad token" }];
  if (path === "/api/agents/taken/rename") return [409, { error: "name taken", alternatives: ["a", "b"] }];
  if (path === "/api/me") return [200, { id: 1, login: "tester", is_owner: true }];
  if (path === "/api/projects" && method === "GET") return [200, [{ id: 3, key: "BB" }]];
  if (path === "/api/epics" && method === "GET") return [200, [{ id: 4, key: "E1" }]];
  if (path === "/api/cycles" && method === "GET") return [200, [{ id: 5, name: "Week 1" }]];
  if (path === "/api/epics/4" && method === "GET") return [200, { id: 4, key: "E1", done: 1.5, total: 2 }];
  if (path === "/api/issues" && method === "GET") {
    return [200, [{ id: 9, key: "BB-1", title: "one <&>", status: "doing" }]];
  }
  if (/^\/api\/issues\/[^/]+$/.test(path) && method === "GET") {
    return [200, {
      id: 9,
      key: "BB-1",
      links: [{ kind: "blocks", target_id: 4 }, { kind: "closes", target_id: 7 }],
      last_handoff: { note: "done: x" },
    }];
  }
  if (/\/claim$/.test(path)) {
    if (path.includes("HELD") && method === "POST") return [409, { error: "claimed by another agent" }];
    if (method === "DELETE") return [204];
    return [200, claim(path.split("/")[3])];
  }
  if (path === "/api/agents" && method === "GET") return [200, [claim("HELD-1"), claim("BB-2")]];
  if (path === "/api/chat/rooms" && method === "GET") {
    return [200, [{ id: 1, name: "lobby", last_message: { id: 4 } }]];
  }
  if (path.endsWith("/messages") && method === "GET") return [200, [{ id: 5, body: "hi" }]];
  if (path === "/api/chat/pushes") return [200, [{ id: 2 }, { id: 3 }]];
  if (path === "/api/chat/dm") return [200, { id: 7 }];
  if (path.startsWith("/api/approvals/") && method === "GET") {
    const id = Number(path.split("/")[3]);
    return [200, { id, agent_name: id === 33 ? "someone else" : "probe", window: id === 32 ? null : { id: 8 } }];
  }
  if (method === "DELETE") return [204];
  return [200, { ok: true, path }];
}

async function startMock() {
  const requests = [];
  const server = createServer((req, res) => {
    let raw = "";
    req.on("data", (chunk) => (raw += chunk));
    req.on("end", () => {
      const url = new URL(req.url, "http://mock");
      const body = raw ? JSON.parse(raw) : null;
      if (body && "pid" in body) body.pid = "PID";
      requests.push({
        method: req.method,
        path: url.pathname,
        query: [...url.searchParams].sort(),
        body,
      });
      const [status, payload] = respond(req.method, url.pathname, body);
      res.writeHead(status, { "content-type": "application/json" });
      res.end(payload === undefined ? "" : JSON.stringify(payload));
    });
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return { server, requests, base: `http://127.0.0.1:${server.address().port}` };
}

const key = "BB-1";
const window = { starts_at: "2026-11-29T02:00:00Z", ends_at: "2026-11-29T04:00:00Z" };

const CALLS = [
  ["whoami"],
  ["list_issues"],
  ["list_issues", { project: "BB", status: "doing", cycle: "week 1", epic: "e1", assignee_id: 2, mine: true, limit: 5, offset: 10 }],
  ["list_issues", { mine: false, offset: 3 }],
  ["get_issue", { key }],
  ["get_issue", { key: "MISSING-1" }],
  ["get_issue", { key: "DENIED-1" }],
  ["board"],
  ["board", { project: "BB", cycle: "5", epic: "4", assignee_id: 1 }],
  ["board", { epic: "nope" }],
  ["create_issue", { title: "t" }],
  ["create_issue", { title: "t", project: "BB", body: "b", priority: "high", estimate: 3, labels: ["a"], epic: "E1", cycle: "Week 1", junk: 1 }],
  ["update_issue", { key }],
  ["update_issue", { key, status: "review", priority: "low", title: "", body: "", estimate: null, labels: [], epic: null, cycle: null, unassign: true }],
  ["update_issue", { key, epic: "E1", cycle: "Week 1", estimate: 2, assign_to_me: true }],
  ["update_issue", { key, add_links: [{ kind: "relates-to", target: "12" }, { kind: "blocks", target: "4" }], remove_links: [{ kind: "blocks", target: "4" }] }],
  ["update_issue", { key, add_links: [{ kind: "blocked-by", target: "BB-2" }] }],
  ["move_issue", { key, status: "done" }],
  ["delete_issue", { key }],
  ["move_issue_project", { key, project: "eco" }],
  ["comment", { key, body: "hello" }],
  ["activity", { key }],
  ["list_artifacts", { key }],
  ["attach_artifact", { key, kind: "diff", filename: "a.diff", data_base64: "aGk=" }],
  ["attach_artifact", { key, kind: "other", filename: "a", data_base64: "aGk=", mime: "text/plain", comment_id: 2, review_ref: "r", agent_name: "other" }],
  ["record_commit", { repo: "o/r", sha: " abc ", issue: key }],
  ["record_commit", { repo: "o/r", sha: "abc", issue: key, note: "n", model: "m", provider: "p", patch_id: "pp", tree_sha: "tt" }],
  ["list_projects"],
  ["list_epics"],
  ["list_cycles"],
  ["get_epic", { epic: "E1" }],
  ["create_epic", { key: "ab", title: "t" }],
  ["create_epic", { key: "ab", title: "t", description: "d", project: "bb" }],
  ["update_epic", { epic: "E1", title: "t", description: null, archived: true }],
  ["delete_epic", { epic: "E1" }],
  ["create_cycle", { name: "n", starts_on: "2026-01-01", ends_on: "2026-01-07", project_ids: [3] }],
  ["update_cycle_projects", { cycle: "Week 1", project_ids: [] }],
  ["start_cycle", { cycle: "Week 1" }],
  ["end_cycle", { cycle: "5" }],
  ["end_cycle", { cycle: "nope" }],
  ["list_repos"],
  ["create_project", { key: "ab", name: "n" }],
  ["create_project", { key: "ab", name: "n", forgejo_repo: "o/r" }],
  ["update_project", { project: "BB", name: "n", archived: false, forgejo_repo: null }],
  ["update_project", { project: "nope" }],
  ["add_repo", { repo: "o/r", key: "ab" }],
  ["add_repo", { repo: "o/r", key: "ab", name: "n" }],
  ["remove_repo", { repo: "o/r" }],
  ["reconcile"],
  ["claim_issue", { key }],
  ["claim_issue", { key, agent_name: " other ", mode: "intent", message: "m", session_id: "s", state: "planned", note: "n", branch: "b", worktree: "w", repo: "r", pr_url: "u", pr_number: 1, head_sha: "h" }],
  ["claim_issue", { key: "HELD-1" }],
  ["claim_issue", { key: "HELD-9" }],
  ["update_claim", { key }],
  ["update_claim", { key, agent_name: "probe", state: "blocked", message: null, session_id: null, note: null, branch: "b", pr_number: null }],
  ["dispatch_issue", { key, agent_name: "crumb" }],
  ["dispatch_issue", { key, agent_name: "crumb", from_agent_name: "boss", note: "go" }],
  ["clear_dispatch", { key }],
  ["list_agent_dispatches"],
  ["list_agent_dispatches", { agent_name: "two words" }],
  ["release_claim", { key, note: "done: a & b" }],
  ["release_claim", { key, agent_name: "two words", no_note: true }],
  ["set_agent_message", { message: "" }],
  ["resume_claims"],
  ["resume_claims", { agent_name: "nobody" }],
  ["chat_push", { room: "lobby", enabled: true }],
  ["chat_push", { room: "lobby", enabled: false }],
  ["chat_pushes"],
  ["chat_pushes", { after: 1, ack: true }],
  ["chat_rooms"],
  ["chat_read"],
  ["chat_read", { room: "1", after: 2, limit: 10 }],
  ["chat_read", { with: "friend" }],
  ["chat_read", { room: "nope" }],
  ["chat_wait"],
  ["chat_wait", { with: "friend", after: 3, timeout: 5 }],
  ["chat_send", {}],
  ["chat_send", { body: "hi" }],
  ["chat_send", { to: "friend", uploads: [1] }],
  ["chat_upload", { filename: "a.png", data_base64: "aGk=" }],
  ["chat_create_room", { name: "puns" }],
  ["chat_create_room", { name: "puns", description: "d" }],
  ["suggest_agent_names"],
  ["suggest_agent_names", { count: 2 }],
  ["list_agents"],
  ["agent_status"],
  ["import_markdown", { project: "BB", markdown: "## a", dry_run: true, repair: false }],
  ["create_approval_ask", { title: "t" }],
  ["create_approval_ask", { title: "t", kind: "maintenance", urgency: "high", checklist: ["c"], attachments: [{ artifact_id: 1, junk: 2 }], window: { ...window, services: ["s"] } }],
  ["revise_approval_ask", { id: 31, expires_at: null, window: { title: "w" } }],
  ["comment_on_approval", { id: 31, body_md: "b" }],
  ["withdraw_approval", { id: 31 }],
  ["withdraw_approval", { id: 31, note: "n" }],
  ["get_approval", { id: 31 }],
  ["list_my_approvals"],
  ["list_my_approvals", { status: "pending", kind: "info", limit: 5 }],
  ["propose_maintenance_window", { title: "t", ...window, issue: key, summary: "s", services: ["a"] }],
  ["propose_maintenance_window", { title: "t", ...window, ask_id: 31, summary: "ignored" }],
  ["propose_maintenance_window", { title: "t", ...window, ask_id: 32 }],
  ["propose_maintenance_window", { title: "t", ...window, ask_id: 33 }],
  ["list_maintenance_windows"],
  ["list_maintenance_windows", { from: "a", to: "b", status: "approved", project: "BB" }],
  ["inbox"],
  ["inbox", { unread_only: true }],
  ["mark_notification_read", { id: 4 }],
  ["mark_all_notifications_read"],
  ["get_notification_prefs"],
  ["set_notification_prefs", { assigned: true, mention: false, cycle: true, digest: false }],
  ["name_agent", { agent_name: "Taken" }],
  ["name_agent", { agent_name: " Toasty Pretzel ", message: "hi" }],
  ["name_agent", { agent_name: "taken" }],
  ["name_agent", { agent_name: "  " }],
  ["list_issues", { status: "nope", limit: 0 }],
  ["create_issue", {}],
  ["chat_wait", { timeout: "soon" }],
  ["no_such_tool"],
];

async function transcript(command, args) {
  const mock = await startMock();
  const configDir = mkdtempSync(join(tmpdir(), "bb383-parity-"));
  const transport = new StdioClientTransport({
    command,
    args,
    env: cleanEnv({
      BREADBOARD_SERVER: mock.base,
      BREADBOARD_TOKEN: "test-token",
      BREADBOARD_SESSION_ID: "ses_parity",
      BREADBOARD_CHAT_POLLER: "0",
      XDG_CONFIG_HOME: configDir,
    }),
    stderr: "ignore",
  });
  const client = new Client({ name: "bb383-parity", version: "1.0.0" });
  try {
    await client.connect(transport);
    const tools = (await client.listTools()).tools;
    const steps = [];
    for (const [name, callArgs] of CALLS) {
      mock.requests.length = 0;
      const result = await client.callTool({ name, arguments: callArgs ?? {} });
      const comparable = JSON.parse(JSON.stringify(result).replaceAll(mock.base, "MOCK"));
      steps.push({ name, args: callArgs, result: comparable, requests: [...mock.requests] });
    }
    const state = JSON.parse(readFileSync(join(configDir, "breadboard", "agent.json"), "utf8"));
    return { tools, steps, state: { name: state.name, session_id: state.session_id, keys: Object.keys(state) } };
  } finally {
    await client.close().catch(() => {});
    await new Promise((resolve) => mock.server.close(resolve));
    rmSync(configDir, { recursive: true, force: true });
  }
}

test(
  "every tool behaves the same in both implementations",
  { skip: !process.env.BREADBOARD_MCP_BIN && "set BREADBOARD_MCP_BIN to compare" },
  async () => {
    const want = await transcript(process.execPath, [MCP_SERVER]);
    const got = await transcript(process.env.BREADBOARD_MCP_BIN, []);
    assert.deepEqual(got.tools, want.tools, "tools/list");
    const exercised = new Set(CALLS.map(([name]) => name));
    for (const tool of want.tools) assert.ok(exercised.has(tool.name), `${tool.name} is not exercised`);
    for (let i = 0; i < want.steps.length; i++) {
      const label = `#${i} ${want.steps[i].name} ${JSON.stringify(want.steps[i].args)}`;
      assert.deepEqual(got.steps[i].result, want.steps[i].result, `${label}: result`);
      assert.deepEqual(got.steps[i].requests, want.steps[i].requests, `${label}: REST requests`);
    }
    assert.deepEqual(got.state, want.state, "agent.json");
  },
);
