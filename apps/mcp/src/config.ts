// Configuration for the breadboard MCP server.
//
// Two modes:
//   stdio (default): one local client, token from env or ~/.config/breadboard/cli.toml.
//   http: a hosted multi-user endpoint. Every request carries its own bearer
//         token, so the process token and agent name are deliberately ignored.

import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

export type McpMode = "stdio" | "http";

export interface ApiConfig {
  server: string;
  /** Only set in stdio mode. HTTP mode resolves a token per request. */
  token?: string;
  /** Only set in stdio mode. HTTP mode has one identity per caller. */
  agent?: string;
}

export interface HttpSettings {
  host: string;
  port: number;
  /** Largest accepted MCP request body, in bytes. */
  maxBodyBytes: number;
  /** Per-user request refill per minute after auth. 0 disables the limiter. */
  ratePerMinute: number;
  /** Per-user burst capacity. */
  rateBurst: number;
  /** Token validations per minute across the whole process. 0 disables. */
  authAttemptsPerMinute: number;
  /** Token validation burst across the whole process. */
  authAttemptsBurst: number;
  /** Token validations per minute from one source address. 0 disables. */
  sourceAttemptsPerMinute: number;
  /** Token validation burst from one source address. */
  sourceAttemptsBurst: number;
  /** Requests handled at once before the server answers 503. */
  maxConcurrent: number;
  /** Requests one user may hold at once, so one caller cannot starve the rest. */
  maxConcurrentPerUser: number;
  /** How long a validated token stays cached, in ms. 0 validates every request. */
  authCacheMs: number;
  /** How long a refused token stays cached, in ms. */
  negativeCacheMs: number;
  /** Longest chat_wait hold in HTTP mode, in ms; the client re-issues. */
  maxWaitMs: number;
  /** Read the first X-Forwarded-For hop for source limits (behind a trusted proxy). */
  trustProxy: boolean;
}

export interface Settings {
  mode: McpMode;
  http: HttpSettings;
}

const DEFAULT_SERVER = "https://breadboard.breadway.dev";
const MiB = 1024 * 1024;

function intEnv(name: string, fallback: number): number {
  const raw = process.env[name];
  if (raw === undefined || raw.trim() === "") return fallback;
  const value = Number(raw);
  if (!Number.isFinite(value) || value < 0) {
    throw new Error(`${name} must be a non-negative number, got '${raw}'`);
  }
  return Math.floor(value);
}

function strEnv(...names: string[]): string | undefined {
  for (const name of names) {
    const value = process.env[name];
    if (value !== undefined && value.trim() !== "") return value.trim();
  }
  return undefined;
}

/**
 * The local API client config. `allowLocalToken` is false in HTTP mode: a
 * hosted server must never fall back to a token from its own environment or
 * from the operator's cli.toml.
 */
export function loadApiConfig(options: { allowLocalToken: boolean }): ApiConfig {
  if (!options.allowLocalToken) {
    return { server: strEnv("BREADBOARD_SERVER") ?? DEFAULT_SERVER };
  }
  let server = strEnv("BREADBOARD_SERVER") ?? "";
  let token = process.env.BREADBOARD_TOKEN;
  let agent: string | undefined;
  try {
    const raw = readFileSync(
      join(process.env.XDG_CONFIG_HOME ?? join(homedir(), ".config"), "breadboard", "cli.toml"),
      "utf8",
    );
    if (!server) server = raw.match(/^\s*server\s*=\s*"([^"]+)"/m)?.[1] ?? "";
    if (!token) token = raw.match(/^\s*token\s*=\s*"([^"]+)"/m)?.[1];
    agent = raw.match(/^\s*agent\s*=\s*"([^"]+)"/m)?.[1]?.trim() || undefined;
  } catch {
    /* no config file */
  }
  if (!server) server = DEFAULT_SERVER;
  return { server, token, agent: strEnv("BREADBOARD_AGENT") || agent };
}

function usage(): string {
  return [
    "breadboard-mcp [--http|--stdio] [--host <addr>] [--port <n>]",
    "",
    "  --http        serve MCP over Streamable HTTP (multi-user, bearer auth)",
    "  --stdio       serve MCP over stdio (default; one local user)",
    "  --host <a>    HTTP bind address (default 127.0.0.1, env BREADBOARD_MCP_HOST)",
    "  --port <n>    HTTP port, 0 picks a free one (default 7408, env BREADBOARD_MCP_PORT)",
    "",
    "HTTP mode reads BREADBOARD_SERVER for the breadboard API origin and never",
    "uses BREADBOARD_TOKEN: every request must send its own Authorization header.",
  ].join("\n");
}

/** Parse flags and the BREADBOARD_MCP_* environment into one settings object. */
export function loadSettings(argv: string[]): Settings {
  let mode: McpMode | undefined;
  let host: string | undefined;
  let port: number | undefined;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--http") mode = "http";
    else if (arg === "--stdio") mode = "stdio";
    else if (arg === "--host") host = argv[++i];
    else if (arg.startsWith("--host=")) host = arg.slice("--host=".length);
    else if (arg === "--port") port = Number(argv[++i]);
    else if (arg.startsWith("--port=")) port = Number(arg.slice("--port=".length));
    else if (arg === "--help" || arg === "-h") {
      console.log(usage());
      process.exit(0);
    } else {
      throw new Error(`unknown argument '${arg}'\n\n${usage()}`);
    }
  }

  const envMode = strEnv("BREADBOARD_MCP_TRANSPORT", "MCP_TRANSPORT")?.toLowerCase();
  if (!mode && envMode) {
    if (envMode !== "http" && envMode !== "stdio") {
      throw new Error(`MCP transport must be 'http' or 'stdio', got '${envMode}'`);
    }
    mode = envMode;
  }
  if (!mode) mode = "stdio";

  const resolvedPort = port ?? intEnv("BREADBOARD_MCP_PORT", 7408);
  if (!Number.isInteger(resolvedPort) || resolvedPort < 0 || resolvedPort > 65535) {
    throw new Error(`port must be an integer between 0 and 65535, got '${resolvedPort}'`);
  }

  return {
    mode,
    http: {
      host: host ?? strEnv("BREADBOARD_MCP_HOST") ?? "127.0.0.1",
      port: resolvedPort,
      // The artifact route accepts 72 MiB of base64 (MAX_BASE64_BODY_BYTES,
      // a 50 MiB decoded CI log) and the tool documents 10/25/50 MB uploads.
      // 80 MiB carries the largest documented upload plus JSON-RPC overhead.
      maxBodyBytes: intEnv("BREADBOARD_MCP_MAX_BODY_BYTES", 80 * MiB),
      ratePerMinute: intEnv("BREADBOARD_MCP_RATE_PER_MIN", 120),
      rateBurst: intEnv("BREADBOARD_MCP_RATE_BURST", 60),
      authAttemptsPerMinute: intEnv("BREADBOARD_MCP_AUTH_ATTEMPTS_PER_MIN", 300),
      authAttemptsBurst: intEnv("BREADBOARD_MCP_AUTH_ATTEMPTS_BURST", 100),
      sourceAttemptsPerMinute: intEnv("BREADBOARD_MCP_SOURCE_ATTEMPTS_PER_MIN", 60),
      sourceAttemptsBurst: intEnv("BREADBOARD_MCP_SOURCE_ATTEMPTS_BURST", 30),
      // Buffered bodies are the memory bound: 8 concurrent requests at the
      // 80 MiB cap is under 1 GiB of body data in the worst case.
      maxConcurrent: Math.max(1, intEnv("BREADBOARD_MCP_MAX_CONCURRENT", 8)),
      maxConcurrentPerUser: Math.max(1, intEnv("BREADBOARD_MCP_MAX_CONCURRENT_PER_USER", 4)),
      authCacheMs: intEnv("BREADBOARD_MCP_AUTH_CACHE_MS", 30_000),
      negativeCacheMs: intEnv("BREADBOARD_MCP_NEGATIVE_CACHE_MS", 5_000),
      maxWaitMs: Math.max(1_000, intEnv("BREADBOARD_MCP_HTTP_MAX_WAIT_MS", 25_000)),
      trustProxy: ["1", "true", "yes", "on"].includes(
        (strEnv("BREADBOARD_MCP_TRUST_PROXY") ?? "").toLowerCase(),
      ),
    },
  };
}
