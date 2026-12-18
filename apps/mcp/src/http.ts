// Hosted Streamable HTTP transport for the breadboard MCP.
//
// One process serves several users, so the process holds no caller identity:
// every request presents its own bearer token, resolves to its own API client,
// and gets its own McpServer + transport instance. The transport is stateless
// (`sessionIdGenerator: undefined`, JSON responses), so there is no session
// state that could cross between users.
//
// Abuse controls, in the order they apply:
//   1. global and per-source auth-attempt buckets in front of token
//      validation, so rotating bogus tokens cannot amplify /api/me calls,
//   2. per-user request bucket after a token resolves,
//   3. request body cap, global and per-user concurrency caps,
//   4. client-facing errors that never echo the token or upstream text.

import { createHash } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { ApiError, BreadboardClient, type User } from "@breadboard/api-client";
import type { ApiConfig, HttpSettings } from "./config.js";
import { redactSecrets } from "./redact.js";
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

type CachedRefusal = {
  /** Epoch ms after which this refused token is checked again. */
  expires: number;
};

type Bucket = {
  tokens: number;
  /** Epoch ms of the last refill. */
  at: number;
};

const sha256 = (value: string) => createHash("sha256").update(value).digest("hex");

/** A token bucket per key with a hard entry cap and expiry. */
class KeyedBuckets {
  private buckets = new Map<string, Bucket>();

  constructor(
    private perMinute: number,
    private burst: number,
    private max = MAX_BUCKETS,
  ) {}

  /** Consume one token. Returns 0 on success, else whole seconds to retry. */
  take(key: string): number {
    if (this.perMinute <= 0) return 0;
    const now = Date.now();
    let bucket = this.buckets.get(key);
    if (!bucket) {
      bucket = { tokens: this.burst, at: now };
      this.buckets.set(key, bucket);
    }
    bucket.tokens = Math.min(
      this.burst,
      bucket.tokens + ((now - bucket.at) / 60_000) * this.perMinute,
    );
    bucket.at = now;
    this.prune(now);
    if (bucket.tokens < 1) {
      return Math.max(1, Math.ceil(((1 - bucket.tokens) * 60) / this.perMinute));
    }
    bucket.tokens -= 1;
    return 0;
  }

  private prune(now: number) {
    if (this.buckets.size <= this.max) return;
    const idle = (60_000 / Math.max(1, this.perMinute)) * this.burst * 2;
    for (const [key, bucket] of this.buckets) {
      if (now - bucket.at > Math.max(idle, 10 * 60_000)) this.buckets.delete(key);
    }
    while (this.buckets.size > this.max) {
      const oldest = this.buckets.keys().next().value;
      if (oldest === undefined) break;
      this.buckets.delete(oldest);
    }
  }
}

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

function rpcError(
  res: ServerResponse,
  status: number,
  code: number,
  message: string,
  headers?: Record<string, string>,
) {
  send(res, status, { jsonrpc: "2.0", error: { code, message }, id: null }, headers);
}

/** Thrown when a limiter refuses a request; mapped to 429 with Retry-After. */
class RateLimited extends Error {
  constructor(readonly retryAfter: number) {
    super("rate limit exceeded");
  }
}

export async function runHttp(api: ApiConfig, settings: HttpSettings): Promise<void> {
  const identities = new Map<string, Identity>();
  const refusals = new Map<string, CachedRefusal>();
  const authGlobal = new KeyedBuckets(settings.authAttemptsPerMinute, settings.authAttemptsBurst);
  const authSource = new KeyedBuckets(settings.sourceAttemptsPerMinute, settings.sourceAttemptsBurst);
  const userTraffic = new KeyedBuckets(settings.ratePerMinute, settings.rateBurst);
  const userInflight = new Map<number, number>();
  let inflight = 0;

  function sourceKey(req: IncomingMessage): string {
    if (settings.trustProxy) {
      const header = req.headers["x-forwarded-for"];
      const first = (Array.isArray(header) ? header[0] : header)?.split(",")[0]?.trim();
      if (first) return `addr:${first}`;
    }
    return `addr:${req.socket.remoteAddress ?? "unknown"}`;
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

  function cacheRefusal(hash: string) {
    if (settings.negativeCacheMs <= 0) return;
    if (refusals.size >= MAX_IDENTITIES) {
      const now = Date.now();
      for (const [key, entry] of refusals) {
        if (entry.expires <= now) refusals.delete(key);
      }
      while (refusals.size >= MAX_IDENTITIES) {
        const oldest = refusals.keys().next().value;
        if (oldest === undefined) break;
        refusals.delete(oldest);
      }
    }
    refusals.set(hash, { expires: Date.now() + settings.negativeCacheMs });
  }

  /**
   * Resolve a presented token to its user through GET /api/me. Only a cache
   * miss spends auth-attempt budget, so rotating made-up tokens is capped
   * globally and per source instead of reaching the API once per token.
   * Results are cached by token hash for a short TTL; the token is never
   * stored. Returns null for a token the server refuses and throws
   * RateLimited when the attempt budget is gone.
   */
  async function resolveIdentity(token: string, source: string): Promise<Identity | null> {
    const hash = sha256(token);
    const cached = identities.get(hash);
    if (cached) {
      if (cached.expires > Date.now()) return cached;
      identities.delete(hash);
    }
    const refused = refusals.get(hash);
    if (refused) {
      if (refused.expires > Date.now()) return null;
      refusals.delete(hash);
    }

    const globalRetry = authGlobal.take("global");
    if (globalRetry) throw new RateLimited(globalRetry);
    const sourceRetry = authSource.take(source);
    if (sourceRetry) throw new RateLimited(sourceRetry);

    const client = new BreadboardClient(api.server, token);
    let user: User;
    try {
      user = await withTimeout(client.me(), AUTH_TIMEOUT_MS);
    } catch (error) {
      if (error instanceof ApiError && (error.status === 401 || error.status === 403)) {
        cacheRefusal(hash);
        return null;
      }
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
    // Reject an oversized declared body before reading it.
    const declared = Number(req.headers["content-length"]);
    if (Number.isFinite(declared) && declared > settings.maxBodyBytes) {
      rpcError(res, 413, -32600, "request body too large");
      req.resume();
      return { ok: false };
    }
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
    // JSON parsing needs the whole document in memory anyway, so the body
    // cap times the concurrency caps is the memory bound.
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

      if (!token) {
        rpcError(res, 401, -32001, "unauthorized", {
          "www-authenticate": 'Bearer realm="breadboard-mcp"',
        });
        req.resume();
        return;
      }

      const identity = await resolveIdentity(token, sourceKey(req));
      if (!identity) {
        rpcError(res, 401, -32001, "unauthorized", {
          "www-authenticate": 'Bearer realm="breadboard-mcp"',
        });
        req.resume();
        return;
      }

      // Per-user traffic limit after auth: keyed by user, not token, so a
      // user cannot bypass it by minting more tokens.
      const trafficRetry = userTraffic.take(`user:${identity.user.id}`);
      if (trafficRetry) throw new RateLimited(trafficRetry);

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
      const held = userInflight.get(identity.user.id) ?? 0;
      if (held >= settings.maxConcurrentPerUser) {
        rpcError(res, 503, -32000, "too many concurrent requests for this token", {
          "retry-after": "1",
        });
        req.resume();
        return;
      }
      inflight += 1;
      userInflight.set(identity.user.id, held + 1);
      try {
        const body = await readJsonBody(req, res);
        if (!body.ok) return;

        const server = createBreadboardServer({
          client: new BreadboardClient(api.server, token),
          serverUrl: api.server,
          mode: "http",
          isOwner: identity.isOwner,
          userId: identity.user.id,
          maxWaitMs: settings.maxWaitMs,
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
        const left = (userInflight.get(identity.user.id) ?? 1) - 1;
        if (left <= 0) userInflight.delete(identity.user.id);
        else userInflight.set(identity.user.id, left);
      }
    } catch (error) {
      if (error instanceof RateLimited) {
        rpcError(res, 429, -32000, "rate limit exceeded", {
          "retry-after": String(error.retryAfter),
        });
        req.resume();
        return;
      }
      const message = redactSecrets(
        error instanceof Error ? error.message : String(error),
        token,
      );
      console.error(`breadboard-mcp: request failed: ${message}`);
      rpcError(res, 503, -32000, "upstream unavailable");
    }
  }

  const httpServer = createServer((req, res) => {
    void handle(req, res).catch((error) => {
      console.error(
        `breadboard-mcp: unhandled request error: ${redactSecrets(
          error instanceof Error ? error.message : String(error),
        )}`,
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
