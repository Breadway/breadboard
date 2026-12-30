// Shared fixtures for the MCP integration tests: a scratch breadboard server,
// dev-login users, device-flow tokens, and small process/env helpers.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, rmSync } from "node:fs";
import { createServer as createNetServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { once } from "node:events";

export const REPO_ROOT = fileURLToPath(new URL("../../..", import.meta.url));
export const MCP_SERVER = fileURLToPath(new URL("../dist/index.js", import.meta.url));
/** How to start the MCP under test. BREADBOARD_MCP_BIN runs the same suites
 *  against another implementation, such as the Go binary. */
export const MCP_COMMAND = process.env.BREADBOARD_MCP_BIN || process.execPath;
export const MCP_ARGS = process.env.BREADBOARD_MCP_BIN ? [] : [MCP_SERVER];
export const SERVER_BIN =
  process.env.BREADBOARD_SERVER_BIN ?? join(REPO_ROOT, "target", "debug", "breadboard-server");

export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export async function waitFor(check, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      const value = await check();
      if (value) return value;
    } catch {
      /* not ready yet */
    }
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
    await sleep(100);
  }
}

export async function freePort() {
  const server = createNetServer();
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();
  await new Promise((resolve) => server.close(resolve));
  return port;
}

/** Process env with every BREADBOARD_* variable removed, so a token or session
 *  id in the agent's own environment can never leak into a test. */
export function cleanEnv(extra) {
  const env = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (key.startsWith("BREADBOARD_") || key === "MCP_TRANSPORT") continue;
    env[key] = value;
  }
  return { ...env, ...extra };
}

/** Run the real breadboard server against a throwaway database. */
export async function startScratchServer() {
  assert.ok(
    existsSync(SERVER_BIN),
    `breadboard-server binary missing at ${SERVER_BIN}; run cargo build -p breadboard-server`,
  );
  const dir = mkdtempSync(join(tmpdir(), "bb271-scratch-"));
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  const child = spawn(SERVER_BIN, [], {
    env: cleanEnv({
      BREADBOARD_LISTEN: `127.0.0.1:${port}`,
      BREADBOARD_PUBLIC_URL: base,
      BREADBOARD_DATABASE_PATH: join(dir, "breadboard.db"),
      BREADBOARD_UPLOAD_DIR: join(dir, "uploads"),
      BREADBOARD_DEV_LOGIN: "1",
      BREADBOARD_FORGEJO_API_TOKEN: "",
      BREADBOARD_FORGEJO_OAUTH_CLIENT_ID: "",
      HOME: dir,
      XDG_CONFIG_HOME: join(dir, "config"),
      XDG_DATA_HOME: join(dir, "data"),
      XDG_CACHE_HOME: join(dir, "cache"),
    }),
    stdio: ["ignore", "pipe", "pipe"],
  });
  const logs = [];
  child.stdout.on("data", (chunk) => logs.push(String(chunk)));
  child.stderr.on("data", (chunk) => logs.push(String(chunk)));
  try {
    await waitFor(async () => (await fetch(`${base}/healthz`)).ok, 30_000, "scratch breadboard server");
  } catch (error) {
    child.kill("SIGKILL");
    throw new Error(`${error.message}\n${logs.join("")}`);
  }
  return {
    base,
    dir,
    logs,
    async stop() {
      if (child.exitCode === null) {
        child.kill("SIGTERM");
        await Promise.race([once(child, "exit"), sleep(5_000)]);
        if (child.exitCode === null) child.kill("SIGKILL");
      }
      rmSync(dir, { recursive: true, force: true });
    },
  };
}

/** Dev login: returns the session cookie. The first account created is the
 *  instance owner. */
export async function devLogin(base, login) {
  const res = await fetch(`${base}/auth/dev-login`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ login, name: login }),
  });
  assert.equal(res.status, 200, `dev-login ${login}: ${await res.text()}`);
  const cookie = res.headers.getSetCookie?.()[0] ?? res.headers.get("set-cookie");
  return cookie.split(";")[0];
}

/** Mint an API token through the real device flow, as `breadboard auth login`
 *  does, using only HTTP. */
export async function mintToken(base, cookie) {
  const start = await fetch(`${base}/auth/device`, { method: "POST" });
  assert.equal(start.status, 200);
  const code = await start.json();
  const approve = await fetch(`${base}/auth/device/approve`, {
    method: "POST",
    headers: { "content-type": "application/json", cookie },
    body: JSON.stringify({ user_code: code.user_code }),
  });
  const approveText = await approve.text();
  assert.equal(approve.status, 200, `device approve: ${approveText}`);
  const poll = await fetch(`${base}/auth/device/token`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ device_code: code.device_code }),
  });
  const pollText = await poll.text();
  assert.equal(poll.status, 200, `device poll: ${pollText}`);
  const { access_token } = JSON.parse(pollText);
  assert.match(access_token, /^[0-9a-f]{64}$/);
  return access_token;
}

/** Authenticated REST call against the scratch server. */
export async function rest(base, token, method, path, body) {
  const res = await fetch(`${base}${path}`, {
    method,
    headers: {
      authorization: `Bearer ${token}`,
      ...(body === undefined ? {} : { "content-type": "application/json" }),
    },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const raw = await res.text();
  return { status: res.status, body: raw ? JSON.parse(raw) : null };
}
