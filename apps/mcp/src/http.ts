// Hosted Streamable HTTP transport for the breadboard MCP.
//
// One process serves several users, so the process holds no caller identity:
// every request presents its own bearer token, resolves to its own API client,
// and gets its own McpServer + transport instance. The transport is stateless
// (`sessionIdGenerator: undefined`, JSON responses), so there is no session
// state that could cross between users.
//
// Abuse controls: a per-token token bucket, a request body cap, a bounded
// number of concurrent requests, and client-facing errors that never echo the
// token (or any upstream error text).

import { createHash } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { ApiError, BreadboardClient, type User } from "@breadboard/api-client";
import type { ApiConfig, HttpSettings } from "./config.js";
import { createBreadboardServer, stopBackgroundWork } from "./tools.js";

const AUTH_TIMEOUT_MS = 10_000;
const MAX_IDENTITIES = 1024;
const MAX_BUCKETS = 4096;

type Identity = {
  user: User;
  isOwner: boolean;
  /** Epoch ms after which this cached validation is re-checked. */
  expires: number;
};

type Bucket = {
  tokens: number;
  /** Epoch ms of the last refill. */
  at: number;
};

const sha256 = (value: string) => createHash("sha256").update(value).digest("hex");

function bearerToken(header: string | undefined): string | undefined {
  const match = /^Bearer\s+(.+)$/i.exec(header?.trim() ?? "");
  const token = match?.[1]?.trim();
  return token ? token : undefined;
}

function withTimeout<T>(promise: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("timed out")), ms);
    timer.unref?.();
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error) => {
        clearTimeout(timer);
        reject(error);
      },
    );
  });
}

function send(
  res: ServerResponse,
  status: number,
  body: unknown,
  headers: Record<string, string> = {},
) {
  if (res.headersSent) {
    res.end();
    return;
  }
  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "cache-control": "no-store",
    "x-content-type-options": "nosniff",
    ...headers,
  });
  res.end(JSON.stringify(body));
}

function rpcError(res: ServerResponse, status: number, code: number, message: string, headers?: Record<string, string>) {
  send(res, status, { jsonrpc: "2.0", error: { code, message }, id: null }, headers);
}

/** Keep a secret out of anything we log. */
function redact(text: string, secret?: string): string {
  if (!secret) return text;
  return text.split(secret).join("[redacted]");
}

export async function runHttp(api: ApiConfig, settings: HttpSettings): Promise<void> {
  const identities = new Map<string, Identity>();
  const buckets = new Map<string, Bucket>();
  let inflight = 0;

  /** Token bucket per bearer token hash (or per peer for tokenless requests). */
  function takeToken(key: string): boolean {
    if (settings.ratePerMinute <= 0) return true;
    const now = Date.now();
    let bucket = buckets.get(key);
    if (!bucket) {
      bucket = { tokens: settings.rateBurst, at: now };
      buckets.set(key, bucket);
    }
    bucket.tokens = Math.min(
      settings.rateBurst,
      bucket.tokens + ((now - bucket.at) / 60_000) * settings.ratePerMinute,
    );
    bucket.at = now;
    if (bucket.tokens < 1) return false;
    bucket.tokens -= 1;
    if (buckets.size > MAX_BUCKETS) {
      const cutoff = now - 10 * 60_000;
      for (const [id, entry] of buckets) {
        if (entry.at < cutoff) buckets.delete(id);
      }
      // Still over the cap (a burst of distinct tokens): drop the oldest
      // entries. A dropped bucket only resets that key's limit.
      while (buckets.size > MAX_BUCKETS) {
        const oldest = buckets.keys().next().value;
        if (oldest === undefined) break;
        buckets.delete(oldest);
      }
    }
    return true;
  }

  function cacheIdentity(hash: string, identity: Identity) {
    if (settings.authCacheMs <= 0) return;
    if (identities.size >= MAX_IDENTITIES) {
      const now = Date.now();
      for (const [key, entry] of identities) {
        if (entry.expires <= now) identities.delete(key);
      }
      while (identities.size >= MAX_IDENTITIES) {
        const oldest = identities.keys().next().value;
        if (oldest === undefined) break;
        identities.delete(oldest);
      }
    }
    identities.set(hash, identity);
  }

  /**
   * Resolve a presented token to its user through GET /api/me. Results are
   * cached by token hash for a short TTL; the token itself is never stored.
   * Returns null for a token the server refuses, throws when the server
   * cannot answer (mapped to 503, never to a fallback identity).
   */
  async function resolveIdentity(token: string): Promise<Identity | null> {
    const hash = sha256(token);
    const cached = identities.get(hash);
    if (cached && cached.expires > Date.now()) return cached;
    const client = new BreadboardClient(api.server, token);
    let user: User;
    try {
      user = await withTimeout(client.me(), AUTH_TIMEOUT_MS);
    } catch (error) {
      if (error instanceof ApiError && (error.status === 401 || error.status === 403)) return null;
      throw new Error("authentication service unavailable");
    }
    const identity: Identity = {
      user,
      isOwner: user.is_owner === true,
      expires: Date.now() + settings.authCacheMs,
    };
    cacheIdentity(hash, identity);
    return identity;
  }

  type BodyResult = { ok: true; value: unknown } | { ok: false };

  async function readJsonBody(req: IncomingMessage, res: ServerResponse): Promise<BodyResult> {
    const chunks: Buffer[] = [];
    let size = 0;
    for await (const chunk of req) {
      const buffer = chunk as Buffer;
      size += buffer.length;
      if (size > settings.maxBodyBytes) {
        rpcError(res, 413, -32600, "request body too large");
        req.resume();
        return { ok: false };
      }
      chunks.push(buffer);
    }
    if (size === 0) {
      rpcError(res, 400, -32600, "invalid request: empty body");
      return { ok: false };
    }
    try {
      return { ok: true, value: JSON.parse(Buffer.concat(chunks).toString("utf8")) };
    } catch {
      rpcError(res, 400, -32700, "parse error: invalid JSON");
      return { ok: false };
    }
  }

  async function handle(req: IncomingMessage, res: ServerResponse) {
    const token = bearerToken(req.headers.authorization);
    try {
      const path = new URL(req.url ?? "/", "http://localhost").pathname;
      if (path === "/healthz") {
        send(res, 200, { status: "ok", transport: "streamable-http" });
        req.resume();
        return;
      }
      if (path !== "/mcp") {
        send(res, 404, { error: "not found" });
        req.resume();
        return;
      }

      const rateKey = token ? `token:${sha256(token)}` : `peer:${req.socket.remoteAddress ?? "unknown"}`;
      if (!takeToken(rateKey)) {
        // One token refills in 60/rate seconds; never less than one.
        const retry = Math.max(1, Math.ceil(60 / settings.ratePerMinute));
        rpcError(res, 429, -32000, "rate limit exceeded", { "retry-after": String(retry) });
        req.resume();
        return;
      }

      if (!token) {
        rpcError(res, 401, -32001, "unauthorized", {
          "www-authenticate": 'Bearer realm="breadboard-mcp"',
        });
        req.resume();
        return;
      }

      const identity = await resolveIdentity(token);
      if (!identity) {
        rpcError(res, 401, -32001, "unauthorized", {
          "www-authenticate": 'Bearer realm="breadboard-mcp"',
        });
        req.resume();
        return;
      }

      if (req.method === "GET" || req.method === "DELETE") {
        rpcError(res, 405, -32000, "method not allowed: stateless server, use POST", {
          allow: "POST",
        });
        req.resume();
        return;
      }
      if (req.method !== "POST") {
        rpcError(res, 405, -32000, "method not allowed", { allow: "POST" });
        req.resume();
        return;
      }

      if (inflight >= settings.maxConcurrent) {
        rpcError(res, 503, -32000, "server busy, retry shortly", { "retry-after": "1" });
        req.resume();
        return;
      }
      inflight += 1;
      try {
        const body = await readJsonBody(req, res);
        if (!body.ok) return;

        const server = createBreadboardServer({
          client: new BreadboardClient(api.server, token),
          serverUrl: api.server,
          mode: "http",
          isOwner: identity.isOwner,
          userId: identity.user.id,
        });
        const transport = new StreamableHTTPServerTransport({
          sessionIdGenerator: undefined,
          enableJsonResponse: true,
        });
        res.on("close", () => {
          void transport.close().catch(() => {});
          void server.close().catch(() => {});
        });
        await server.connect(transport);
        await transport.handleRequest(req, res, body.value);
      } finally {
        inflight -= 1;
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      console.error(`breadboard-mcp: request failed: ${redact(message, token)}`);
      rpcError(res, 503, -32000, "upstream unavailable");
    }
  }

  const httpServer = createServer((req, res) => {
    void handle(req, res).catch((error) => {
      console.error(
        `breadboard-mcp: unhandled request error: ${error instanceof Error ? error.message : String(error)}`,
      );
      if (!res.headersSent) rpcError(res, 500, -32603, "internal error");
      else res.end();
    });
  });

  await new Promise<void>((resolve, reject) => {
    httpServer.once("error", reject);
    httpServer.listen(settings.port, settings.host, () => {
      httpServer.removeListener("error", reject);
      resolve();
    });
  });
  const address = httpServer.address();
  const port = typeof address === "object" && address ? address.port : settings.port;
  console.error(
    `breadboard-mcp listening on http://${settings.host}:${port} (streamable http, bearer auth)`,
  );

  await new Promise<void>((resolve) => {
    const shutdown = () => {
      stopBackgroundWork();
      httpServer.close(() => resolve());
      httpServer.closeIdleConnections();
    };
    process.once("SIGINT", shutdown);
    process.once("SIGTERM", shutdown);
  });
}
