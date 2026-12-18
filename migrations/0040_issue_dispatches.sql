-- Issue dispatches (BB-155): deterministic assignment to a named agent
-- instead of first-come claiming.
--
-- While a dispatch is `active`, only the named agent may take an exclusive
-- claim on the issue; the claim transaction itself enforces this (BB-176
-- atomic unit), and a successful claim by the named agent moves the dispatch
-- to `claimed`. Clearing (unassign, or replacement by a newer dispatch)
-- moves it to `cleared` with the reason kept, and normal first-come claiming
-- resumes. History rows are never deleted.
--
-- `dispatched_by_agent_name` is set when an agent dispatched the work: for an
-- agent credential it is bound to the token's proven principal name; under a
-- human bearer token it is the presented orchestrator name (attribution, the
-- same trust level as claim agent_name today). Human dispatches leave it
-- null and record the user instead.

CREATE TABLE issue_dispatches (
    id                        INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id                  INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    agent_name                TEXT NOT NULL,
    note                      TEXT NOT NULL DEFAULT '',
    status                    TEXT NOT NULL DEFAULT 'active'
                              CHECK (status IN ('active', 'claimed', 'cleared')),
    dispatched_by             INTEGER REFERENCES users(id) ON DELETE SET NULL,
    dispatched_by_login       TEXT,
    dispatched_by_agent_name  TEXT,
    cleared_reason            TEXT,
    created_at                TEXT NOT NULL,
    updated_at                TEXT NOT NULL
);

-- At most one active assignment per issue.
CREATE UNIQUE INDEX idx_issue_dispatches_active
    ON issue_dispatches(issue_id) WHERE status = 'active';
CREATE INDEX idx_issue_dispatches_agent ON issue_dispatches(agent_name, status, created_at);
CREATE INDEX idx_issue_dispatches_issue ON issue_dispatches(issue_id, id);
