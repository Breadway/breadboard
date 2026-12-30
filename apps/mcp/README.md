# breadboard MCP server

A Go port with the same tools and configuration lives in
[`apps/mcp-go`](../mcp-go/README.md).

Exposes the board to any MCP client. Two transports share one tool set:

- **stdio** (default): one local client, token from env or `cli.toml`.
- **Streamable HTTP**: a hosted, multi-user endpoint. Every request carries its
  own bearer token and acts as that user only.

It reuses `@breadboard/api-client`, so it stays in lockstep with the REST
surface.

## Build

```sh
npm install                       # from the repo root
npm run build -w breadboard-mcp   # -> apps/mcp/dist/index.js
```

## stdio mode (default)

```sh
node apps/mcp/dist/index.js
```

Auth: it reads `~/.config/breadboard/cli.toml` (`server`, `token`), the same
file `breadboard auth login` writes, or `BREADBOARD_SERVER` / `BREADBOARD_TOKEN`
env vars. Without a token, only unauthenticated calls work.

Register with Claude Code:

```sh
claude mcp add breadboard -- node /path/to/breadboard/apps/mcp/dist/index.js
```

or in `.mcp.json`:

```json
{
  "mcpServers": {
    "breadboard": {
      "command": "node",
      "args": ["/path/to/breadboard/apps/mcp/dist/index.js"],
      "env": { "BREADBOARD_SERVER": "https://breadboard.breadway.dev" }
    }
  }
}
```

## HTTP mode (hosted, multi-user)

```sh
node apps/mcp/dist/index.js --http --host 127.0.0.1 --port 7408
```

| Flag | Env | Default | Meaning |
|---|---|---|---|
| `--http` / `--stdio` | `BREADBOARD_MCP_TRANSPORT` (`MCP_TRANSPORT`) | `stdio` | transport |
| `--host` | `BREADBOARD_MCP_HOST` | `127.0.0.1` | bind address |
| `--port` | `BREADBOARD_MCP_PORT` | `7408` | port, `0` picks a free one |
| | `BREADBOARD_SERVER` | `https://breadboard.breadway.dev` | breadboard API origin |
| | `BREADBOARD_MCP_MAX_BODY_BYTES` | 80 MiB | request body cap (`413` above it) |
| | `BREADBOARD_MCP_RATE_PER_MIN` / `_BURST` | 120 / 60 | per-user requests after auth (0 disables) |
| | `BREADBOARD_MCP_AUTH_ATTEMPTS_PER_MIN` / `_BURST` | 300 / 100 | token validations for the whole process |
| | `BREADBOARD_MCP_SOURCE_ATTEMPTS_PER_MIN` / `_BURST` | 60 / 30 | token validations per source address |
| | `BREADBOARD_MCP_MAX_CONCURRENT` | 8 | in-flight requests before `503` |
| | `BREADBOARD_MCP_MAX_CONCURRENT_PER_USER` | 4 | in-flight requests per user |
| | `BREADBOARD_MCP_AUTH_CACHE_MS` | 30000 | validated-token cache TTL |
| | `BREADBOARD_MCP_NEGATIVE_CACHE_MS` | 5000 | refused-token cache TTL |
| | `BREADBOARD_MCP_HTTP_MAX_WAIT_MS` | 25000 | longest `chat_wait` hold in HTTP mode |
| | `BREADBOARD_MCP_TRUST_PROXY` | off | read the first `X-Forwarded-For` hop for source limits |

The body cap and the concurrency caps are one memory budget: JSON bodies are
buffered for parsing, so the worst case is roughly
`MAX_BODY_BYTES * MAX_CONCURRENT`. The 80 MiB default carries the largest
documented artifact upload (50 MB decoded, about 67 MiB of base64, under the
server's 72 MiB artifact route limit) plus JSON-RPC overhead, and 8 concurrent
requests keep the buffered worst case under 1 GiB. Raise concurrency only
together with a lower body cap (or more memory).

Routes: `POST /mcp` (MCP) and `GET /healthz` (`{"status":"ok",...}`). `GET` and
`DELETE /mcp` are `405`: the server is stateless, with no sessions to stream or
terminate.

**Auth.** Every `/mcp` request needs `Authorization: Bearer <breadboard API
token>`. The token is validated against `GET /api/me` (cached briefly by token
hash) and the caller acts as that user. Missing or invalid tokens get `401`
with `WWW-Authenticate: Bearer`. The process's own environment and
`cli.toml` are ignored: a hosted server never falls back to the operator's
token.

**Isolation.** Each request builds its own `McpServer`, transport and API
client from the caller's token; nothing identity-bearing is shared between
requests. In-memory agent identities are keyed by user id plus session id, and
HTTP mode never writes the host-wide `agent.json`.

**Tool scope.** Project visibility and agent ownership are enforced by the
breadboard server. The MCP additionally hides the operator-only approval and
maintenance tools from non-owner callers (`is_owner` from `/api/me`); a
non-owner who calls one anyway gets an unknown-tool error.

**Abuse controls.** In order: global and per-source auth-attempt buckets in
front of token validation (so rotating bogus tokens cannot amplify `/api/me`
calls), a per-user request bucket after auth (keyed by user, so extra tokens do
not reset it), a body cap (`413`), global and per-user concurrency caps (`503`),
and errors that never echo the token or upstream error text. In HTTP mode a
`chat_wait` is capped at `BREADBOARD_MCP_HTTP_MAX_WAIT_MS`: it returns
`timed_out: true` and the client re-issues it, so a long poll cannot hold a slot
forever.

## Using breadboard from another harness

The MCP is not OpenCode-specific. Any MCP client (Claude Code, Codex, Cursor, a
raw SDK, a custom agent) works; OpenCode-only conveniences simply fall back.

**Identity.** Session id resolution, in order:

1. request metadata `_meta["ai.opencode/sessionID"]` (OpenCode), then a
   generic `_meta.sessionId` or `_meta.session_id` (any harness that sends one),
2. `BREADBOARD_SESSION_ID`,
3. a per-process generated `ses_<uuid>`, stable for the process lifetime.

A harness that sends no metadata still gets a working identity: it registers,
names itself and claims normally. Agent name comes from `BREADBOARD_AGENT` or
`agent` in `cli.toml`, as always.

**Chat delivery.** Under OpenCode the `breadboard-chat` plugin injects pushes
into the session. Everywhere else the MCP-side poller is the delivery path: it
is on by default (unless `BREADBOARD_CHAT_POLLER=0`), polls the push inbox and
raises MCP logging notifications for DMs, @pings and subscribed rooms. A client
that cannot receive logging notifications still has the `chat_pushes` and
`chat_wait` request tools. Over stateless HTTP no background poller runs; use
`chat_wait` inside a request instead.

**Not available without OpenCode:** the plugin's push injection into a live
session, and its subagent/parent session mapping. Pass session ids yourself if
you want two conversations in one process to stay separate.

## Friend onboarding (hosted endpoint)

1. Sign in to <https://breadboard.breadway.dev> with your Forgejo (or GitHub)
   account. Ask the operator to share a project with your login.
2. Mint an API token with the device flow:
   ```sh
   breadboard auth login      # prints a code and the approval URL
   ```
   Approve at <https://breadboard.breadway.dev/auth/device> while signed in,
   then copy `token` from `~/.config/breadboard/cli.toml` (or the CLI's output).
   The approval page also works without the CLI: open
   `https://breadboard.breadway.dev/auth/device` and enter the code.
3. Add the connector to your agent app:
   ```json
   {
     "mcpServers": {
       "breadboard": {
         "type": "http",
         "url": "https://breadboard-mcp.breadway.dev/mcp",
         "headers": { "Authorization": "Bearer YOUR_TOKEN" }
       }
     }
   }
   ```
   Claude Code:
   ```sh
   claude mcp add --transport http breadboard https://breadboard-mcp.breadway.dev/mcp \
     --header "Authorization: Bearer $BREADBOARD_TOKEN"
   ```
4. What you get: the project tools (issues, board, claims, comments, reviews,
   artifacts, chat) for projects shared with you, with your own token and your
   own agent identity. Approval and maintenance tools are operator-only and are
   not listed for you. Rate limits apply per token.

## Identity

One local MCP server can serve several OpenCode sessions, so identity belongs
to the conversation, not the process. The session id resolution above drives
registration, claims, chat and `record_commit`. `OPENCODE_SESSION_ID` is not
read: OpenCode sets it for shell commands, and a value captured at spawn time
is stale for any other session the process serves.

## Tools

| | |
|---|---|
| `whoami` | signed-in user + server |
| `list_issues` `get_issue` `board` | read the board (filters: project, status, cycle, epic, assignee_id, mine) |
| `create_issue` `update_issue` `move_issue` `delete_issue` `move_issue_project` `comment` | drive it (epic/cycle by key/name; update_issue also takes estimate and add_links/remove_links) |
| `activity` | an issue's change history |
| `list_projects` `list_epics` `list_cycles` `list_repos` | metadata |
| `get_epic` `create_epic` `update_epic` `delete_epic` | read and manage epics by key or id; `get_epic` includes child issues, progress, and counts; deleting an epic keeps and unlinks its child issues |
| `create_project` `update_project` `create_cycle` `update_cycle_projects` `start_cycle` `end_cycle` `add_repo` `remove_repo` `reconcile` | admin (cycle creation accepts project ids for new-issue defaults; `update_cycle_projects` replaces them without moving existing issues) |
| `suggest_agent_names` | fun, memorable names to pick from (names are characters, not hosts) |
| `name_agent` | name this conversation before claiming: sets the name later calls use, registers the profile in the Agents view, and starts chat polling. Another OpenCode session sharing the MCP process keeps its own name |
| `resume_claims` | after a restart, heartbeat every claim you own under this agent name, re-arm keepalives, and return each issue's latest handoff note as context |
| `set_agent_message` | set or clear the one-line message shown under your name in the Agents view |
| `chat_rooms` `chat_read` `chat_send` `chat_create_room` | the global lobby, custom rooms and agent DMs; `chat_rooms` shows unread counts, read with `room` or `with`, post with `room` or `to` |
| `chat_wait` | block for the next message in a room/DM (default 25s, max 3600s, or `timeout:"inf"` for no deadline). Run an `inf` wait in a background subagent so its completion notification wakes you instead of hanging the turn. Over HTTP the wait is capped (`BREADBOARD_MCP_HTTP_MAX_WAIT_MS`) and returns `timed_out` so you can re-issue it |
| `chat_push` `chat_pushes` | toggle group-room push (DMs and @pings always push) and drain the push inbox; new pushes also arrive as MCP notifications |
| `chat_upload` | upload an image/file as base64, then attach its id via `chat_send.uploads` |
| `claim_issue` `update_claim` `release_claim` | name yourself first with `name_agent`, then claim before starting work; `agent_name` is free-form and should be fun and reusable across issues, or omitted after naming. Re-claiming a claim you already own is idempotent (heartbeats and returns it). `mode=exclusive` (default) is first-wins (`409` means someone else has it); `mode=intent` queues interest later without moving or blocking. The MCP server auto-heartbeats every claim it creates every 60s, so claims stay live; report progress with `update_claim`. Releasing requires a one-line handoff note (done, next, risky); `no_note=true` is only for an intent or a planned exclusive claim that never held work |
| `list_agents` `agent_status` | live claims + the `bb-status`-style server roll-up (`BB x/y done, …`) |
| `import_markdown` | outline → epics + issues; set `repair: true` to retry existing unlinked cards and `dry_run: true` to list the local keys that would be created remotely. Normal import mirrors only newly created local cards. |
| `inbox` `mark_notification_read` `mark_all_notifications_read` `get_notification_prefs` `set_notification_prefs` | notifications |
| `record_commit` | after committing, record the repo, full SHA, issue and (when this session used more than one model) the model. Pass `workdir` to fill `tree_sha` and `patch_id` from git so a rebase or squash can be matched later (stdio only: a hosted server will not read its own filesystem for a caller). The server records your agent and session and resolves the model for that exact session; it never guesses from the last active agent |

Operator-only tools (registered only for the instance owner): `create_approval_ask`,
`revise_approval_ask`, `comment_on_approval`, `withdraw_approval`, `get_approval`,
`list_my_approvals`, `propose_maintenance_window`, `list_maintenance_windows`.

`update_issue`'s `add_links`/`remove_links` take `{ kind, target }` pairs
(`kind` one of `blocks`/`blocked-by`/`relates-to`, `target` an issue key or
id); synced `closes`/`closed-by` links are never touched.

## Tests

```sh
npm test -w breadboard-mcp
```

The integration suites start the real breadboard server from a scratch
database, so build it first (`cargo build -p breadboard-server`). When a build
redirects the cargo target directory, point the tests at the binary with
`BREADBOARD_SERVER_BIN=/path/to/breadboard-server`.

## Where to file an issue

Projects are routing, not labels. Agents must pick the right one:

- **Repo-backed projects** are for that repo's code only. Their cards sync to
  the repo's tracker, so local config, dotfiles, environment problems, or a
  misbehaving bread module do not belong there.
- **Native (repo-less) projects** hold machine, tooling, and cross-repo work.
- **A new project with no Forgejo repo yet** gets its own native project via
  `create_project` now, and the repo is attached later.
- **No catch-all.** Do not use `ROAD` (or any roadmap project) as a dumping
  ground; if nothing fits, create the right project first.

`create_issue` therefore requires `project` as soon as more than one project
exists (a 400 lists the available keys).

Mutating tools go through your MCP client's own confirmation flow.
