-- Configurable automation (BB-164): every trigger ships disabled, with an
-- owner, a cooldown and a daily run cap, so nothing burns quota on its own.
--
-- `automation_settings` holds one row per trigger key (seeded lazily from the
-- server's trigger definitions on first read, always with enabled = 0).
-- `automation_runs` is the audit and accounting log: every acquired run,
-- failure, and cap or cooldown refusal lands here, which is what makes a
-- reached cap visible in the UI instead of a silent retry loop. Disabled
-- triggers write no rows at all.

CREATE TABLE automation_settings (
    key              TEXT PRIMARY KEY,
    enabled          INTEGER NOT NULL DEFAULT 0,
    owner            TEXT NOT NULL DEFAULT '',
    cooldown_mins    INTEGER NOT NULL DEFAULT 0,
    max_runs_per_day INTEGER NOT NULL DEFAULT 0,
    updated_at       TEXT NOT NULL,
    updated_by       INTEGER REFERENCES users(id) ON DELETE SET NULL
);

CREATE TABLE automation_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    trigger_key TEXT NOT NULL,
    status      TEXT NOT NULL
                CHECK (status IN ('started', 'ran', 'failed', 'skipped_cap', 'skipped_cooldown')),
    detail      TEXT NOT NULL DEFAULT '',
    issue_id    INTEGER REFERENCES issues(id) ON DELETE SET NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE INDEX idx_automation_runs_key_created ON automation_runs(trigger_key, created_at);
CREATE INDEX idx_automation_runs_created ON automation_runs(created_at);
