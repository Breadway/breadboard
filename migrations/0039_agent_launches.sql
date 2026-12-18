-- Agent launches (BB-156): one row per launch attempt from the Agents page.
-- The server never executes shell. A human operator creates a launch for a
-- chosen machine; the server sends a typed, HMAC-signed job to that machine's
-- allowlisted runner and records the outcome here. A failed attempt is a row
-- with status 'failed' and the reason in `error`, so the failure shows on the
-- agent card instead of only in a log. The latest row per agent name feeds the
-- roster machine, area, model and persistence fields.

CREATE TABLE agent_launches (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_name        TEXT NOT NULL,
    machine           TEXT NOT NULL,
    area              TEXT NOT NULL DEFAULT '',
    model             TEXT NOT NULL DEFAULT '',
    opening_prompt    TEXT NOT NULL DEFAULT '',
    persistent        INTEGER NOT NULL DEFAULT 0,
    restart_policy    TEXT NOT NULL DEFAULT 'off'
                      CHECK (restart_policy IN ('off', 'always', 'on-failure')),
    status            TEXT NOT NULL DEFAULT 'pending'
                      CHECK (status IN ('pending', 'launched', 'failed')),
    session_id        TEXT,
    error             TEXT,
    requested_by      INTEGER REFERENCES users(id) ON DELETE SET NULL,
    requested_by_login TEXT,
    created_at        TEXT NOT NULL,
    updated_at        TEXT NOT NULL
);

CREATE INDEX idx_agent_launches_agent ON agent_launches(agent_name, id);
CREATE INDEX idx_agent_launches_pending ON agent_launches(status, created_at);
