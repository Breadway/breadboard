# breadboard MCP server (Go)

A Go port of [`apps/mcp`](../mcp/README.md): the same tools, argument schemas,
result shapes, flags and environment variables, over stdio or stateless
Streamable HTTP. That README is the reference for behaviour and configuration.
The TypeScript server stays in the tree for comparison and rollback.

## Build

```sh
cd apps/mcp-go
CGO_ENABLED=0 go build -trimpath -o bin/breadboard-mcp .
```

The result is one static binary with no Node runtime. To use it, replace
`node /path/to/apps/mcp/dist/index.js` with the binary path; flags are the same.

## Tests

```sh
go test -race ./...
```

The integration suites in `apps/mcp/test` run against either server:

```sh
cargo build -p breadboard-server
npm run build -w @breadboard/api-client
BREADBOARD_MCP_BIN=$PWD/apps/mcp-go/bin/breadboard-mcp npm test -w breadboard-mcp
```

With `BREADBOARD_MCP_BIN` set, `parity.test.mjs` also drives every tool through
both servers and requires identical results and REST requests. A change to a
tool has to be made in both while both exist.

## Differences from the TypeScript server

Fixes:

- Path arguments (issue keys, agent and repo names) are URL-escaped, so a value
  such as `../projects/1` cannot reach another route.
- `name_agent` renames move claim keepalives to the new name. The TypeScript
  keepalive kept using the old name, got `404` and stopped.
- A keepalive also stops on `401`.
- `agent.json` is replaced atomically.
- In stdio mode a failed connection reports its cause, not just `fetch failed`.

Protocol details that differ because the SDKs differ:

- Protocol version `2024-10-07` is answered with the latest version.
- Error messages and codes for unsupported methods (`resources/list`, unknown
  methods) and for an invalid `logging/setLevel` are mcp-go's.
- Argument validation messages match for the common cases, not for every
  possible input.
- A numeric id passed as a string must be a plain integer (`"12"`, not `"1e1"`).
- `HTTP_PROXY` / `HTTPS_PROXY` are honoured for API calls.

## Memory

A large upload costs more here than in Node. With 8 concurrent 66 MiB
`attach_artifact` calls, peak RSS was about 2.1 GiB when built with Go 1.25 or
1.26 and 1.9 GiB with Go 1.27 (Node: 1.1 GiB). `GOMEMLIMIT=900MiB` brought the
1.27 build to about 1.5 GiB. Size a hosted deployment accordingly, or lower
`BREADBOARD_MCP_MAX_BODY_BYTES` / `BREADBOARD_MCP_MAX_CONCURRENT`.
