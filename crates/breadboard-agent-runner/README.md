# breadboard-agent-runner

The small per-machine service behind agent launching (BB-156). The breadboard
server never executes shell and never picks a machine for the operator: it
sends this runner one typed, HMAC-signed job per launch, and the runner runs
exactly one operator-configured command template on that machine.

## Job contract

`POST /v1/launch`

Headers:

- `x-breadboard-timestamp`: unix seconds. Outside a 300 second skew window
  the job is refused, so a captured job cannot be replayed later.
- `x-breadboard-signature`: hex HMAC-SHA256 of `{timestamp}.{body}` under the
  shared machine secret.

Body (strict: unknown fields are refused):

```json
{
  "launch_id": 7,
  "agent_name": "crumb-launch",
  "machine": "hermes-test",
  "area": "breadboard web",
  "model": "test-model-1",
  "opening_prompt": "Start with BB-156",
  "persistent": true,
  "restart_policy": "on-failure"
}
```

Success answers `{ "session_id": "...", "machine": "...", "launch_id": 7 }`.
Any failure answers `{ "error": "..." }` with a 4xx or 5xx status; the server
records that reason on the launch row and the Agents page shows it on the
agent card. `GET /healthz` answers `{ machine, ok }`.

## Configuration (environment)

- `BREADBOARD_RUNNER_MACHINE` (required): this runner's machine name. Jobs
  naming any other machine are refused.
- `BREADBOARD_RUNNER_SECRET` (required): HMAC secret shared with the server.
  The server reads its copy from the env var named by that machine's
  `secret_env` in `[[launch.machines]]`.
- `BREADBOARD_RUNNER_BIND` (required): `host:port` to listen on.
- `BREADBOARD_RUNNER_COMMAND` (optional): JSON array argv template, for
  example `["opencode","run","--model","{model}","{prompt}"]`. Placeholders
  `{agent_name}`, `{machine}`, `{area}`, `{model}`, `{launch_id}` and
  `{prompt}` are replaced per argv token. No shell is ever involved, and the
  request cannot influence the program or flags. Unset means every launch
  fails with a clear 503 until configured.
- `BREADBOARD_RUNNER_TIMEOUT_SECS` (optional, default 120): how long the
  command may run before the launch is failed as timed out.

The command must start the session, print its id (a JSON object with
`session_id`, or a lone `ses_...` token), and exit promptly. The runner never
echoes command stderr back: it may contain the opening prompt or other local
detail.

Installing and pointing this runner at real machines (hermes, hestia, aegis)
is operator deployment work, not part of the server change: the server fails
closed with a recorded reason until a machine is configured in
`[[launch.machines]]` and its runner answers.
