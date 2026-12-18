#!/usr/bin/env node
// MCP server for breadboard. Exposes the board over stdio (the default, for a
// local single-user install) or over hosted Streamable HTTP (multi-user: every
// request carries its own bearer token).
//
// stdio config, in order of precedence:
//   BREADBOARD_SERVER / BREADBOARD_TOKEN env vars
//   ~/.config/breadboard/cli.toml   (server, token; written by `breadboard auth login`)
//
// HTTP mode ignores the process token and cli.toml entirely: it reads
// BREADBOARD_SERVER for the API origin and requires Authorization on every
// request. See `--help` for the flags.

import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { BreadboardClient } from "@breadboard/api-client";
import { loadApiConfig, loadSettings } from "./config.js";
import { runHttp } from "./http.js";
import { createBreadboardServer, stopBackgroundWork } from "./tools.js";

let settings;
try {
  settings = loadSettings(process.argv.slice(2));
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(2);
}

if (settings.mode === "http") {
  const api = loadApiConfig({ allowLocalToken: false });
  await runHttp(api, settings.http);
} else {
  const cfg = loadApiConfig({ allowLocalToken: true });
  const client = new BreadboardClient(cfg.server, cfg.token);
  const server = createBreadboardServer({
    client,
    serverUrl: cfg.server,
    mode: "stdio",
    isOwner: true,
    configuredAgent: cfg.agent,
  });
  // Clear timers and leave: a signal handler replaces Node's default exit.
  const shutdown = () => {
    stopBackgroundWork();
    process.exit(0);
  };
  process.once("SIGINT", shutdown);
  process.once("SIGTERM", shutdown);
  await server.connect(new StdioServerTransport());
  console.error(
    `breadboard-mcp ready -> ${cfg.server}${cfg.token ? "" : " (no token: read-only calls will 401)"}`,
  );
}
