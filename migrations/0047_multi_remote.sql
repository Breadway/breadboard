-- Multi-remote projects: primary + mirror remotes per project (BB-366).
--
-- Building on the single-provider model (projects.provider + forgejo_repo,
-- issues.provider + forgejo_ref from 0036), a project gains explicit remotes
-- with roles. The primary remote stays mirrored into projects.provider /
-- forgejo_repo for compatibility; the other provider's remote (when
-- attached) is a mirror whose events dedupe onto the primary card instead
-- of creating new ones. Issues gain a secondary (mirror) ref alongside the
-- canonical ref; comments gain a secondary external id plus source
-- attribution for echo suppression; repo sync state gains per-remote
-- health (ETag cursor, last error/event/reconcile, head SHA for mirror
-- lag); webhook deliveries dedupe by provider delivery id; PR cards carry
-- a read-only CI/review snapshot.

-- Per-project mirror-write settings (both off by default).
ALTER TABLE projects ADD COLUMN mirror_comments INTEGER NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN mirror_labels INTEGER NOT NULL DEFAULT 0;

CREATE TABLE project_remotes (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id  INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    provider    TEXT    NOT NULL,              -- forgejo | github
    repo        TEXT    NOT NULL,              -- owner/repo on that provider
    role        TEXT    NOT NULL DEFAULT 'primary',  -- primary | mirror
    base_branch TEXT,
    enabled     INTEGER NOT NULL DEFAULT 1,
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    UNIQUE (provider, repo)
);

CREATE INDEX idx_project_remotes_project ON project_remotes(project_id, role);

-- Backfill: every existing repo mapping becomes its project's primary remote.
INSERT INTO project_remotes (project_id, provider, repo, role, enabled, created_at, updated_at)
SELECT id, provider, forgejo_repo, 'primary', 1,
       strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
FROM projects
WHERE forgejo_repo IS NOT NULL;

-- Comment sync attribution + secondary id (BB-366 section 5).
ALTER TABLE comments ADD COLUMN secondary_external_id INTEGER;
ALTER TABLE comments ADD COLUMN source_provider TEXT;
ALTER TABLE comments ADD COLUMN external_url TEXT;

CREATE UNIQUE INDEX idx_comments_secondary_external ON comments(issue_id, secondary_external_id);

-- Per-remote sync health + conditional-reconcile cursor (sections 3/10).
ALTER TABLE repo_sync_state ADD COLUMN etag TEXT;
ALTER TABLE repo_sync_state ADD COLUMN last_error TEXT;
ALTER TABLE repo_sync_state ADD COLUMN last_event_at TEXT;
ALTER TABLE repo_sync_state ADD COLUMN last_reconcile_at TEXT;
ALTER TABLE repo_sync_state ADD COLUMN head_sha TEXT;

-- Webhook delivery idempotency (section 3): one row per provider delivery.
CREATE TABLE webhook_deliveries (
    provider     TEXT NOT NULL,
    delivery_id  TEXT NOT NULL,
    received_at  TEXT NOT NULL,
    PRIMARY KEY (provider, delivery_id)
);

-- sync_log.source enum guard (0045) predates GitHub/multi-remote sources;
-- widen the whitelist (applied migrations are checksum-locked, so this
-- replaces the triggers instead of editing 0045).
DROP TRIGGER sync_log_enum_insert;
DROP TRIGGER sync_log_enum_update;

CREATE TRIGGER sync_log_enum_insert BEFORE INSERT ON sync_log
WHEN NEW.source NOT IN ('breadboard', 'forgejo_webhook', 'forgejo_reconcile', 'github_webhook', 'github_reconcile', 'forgejo_mirror', 'github_mirror')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in sync_log');
END;

CREATE TRIGGER sync_log_enum_update BEFORE UPDATE OF source ON sync_log
WHEN NEW.source NOT IN ('breadboard', 'forgejo_webhook', 'forgejo_reconcile', 'github_webhook', 'github_reconcile', 'forgejo_mirror', 'github_mirror')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in sync_log');
END;

-- Read-only PR CI/review snapshot on cards (section 4).
CREATE TABLE pr_ci_state (
    issue_id        INTEGER PRIMARY KEY REFERENCES issues(id) ON DELETE CASCADE,
    provider        TEXT    NOT NULL,
    pr_state        TEXT    NOT NULL,   -- open | closed | merged
    review_decision TEXT,               -- approved | changes_requested | commented | pending
    head_sha        TEXT,
    checks_json     TEXT    NOT NULL DEFAULT '[]',
    updated_at      TEXT    NOT NULL
);

CREATE INDEX idx_pr_ci_head ON pr_ci_state(head_sha);

-- Secondary (mirror) refs per card (BB-366 section 2), plus a
-- provider-scoped canonical uniqueness. The 0001 constraint
-- UNIQUE(forgejo_repo, forgejo_number) has no provider column, so on a
-- same-slug dual-host pilot a GitHub #7 and a Forgejo #7 (different
-- issues) cannot coexist as canonical refs — and a flip swap aborts.
-- Rebuild issues with UNIQUE(provider, forgejo_repo, forgejo_number)
-- via rename-swap: children reference the table by name, so they land
-- on the new table; the old table (and its indexes/triggers) drops
-- before the names are recreated. Column set mirrors the schema as of
-- 0046, plus the alt_* secondary-ref columns (NULL on existing rows).
CREATE TABLE issues_new (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    key            TEXT    NOT NULL UNIQUE,
    project_id     INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title          TEXT    NOT NULL,
    body           TEXT    NOT NULL DEFAULT '',
    status         TEXT    NOT NULL DEFAULT 'backlog',
    priority       TEXT    NOT NULL DEFAULT 'none',
    type           TEXT    NOT NULL DEFAULT 'issue',
    estimate       INTEGER,
    assignee_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    reporter_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    epic_id        INTEGER REFERENCES epics(id) ON DELETE SET NULL,
    cycle_id       INTEGER REFERENCES cycles(id) ON DELETE SET NULL,
    forgejo_repo   TEXT,
    forgejo_number INTEGER,
    created_at     TEXT    NOT NULL,
    updated_at     TEXT    NOT NULL,
    milestone      TEXT,
    provider       TEXT    NOT NULL DEFAULT 'forgejo',
    alt_provider   TEXT,
    alt_repo       TEXT,
    alt_number     INTEGER,
    UNIQUE (provider, forgejo_repo, forgejo_number)
);

INSERT INTO issues_new (id, key, project_id, title, body, status, priority, type,
                        estimate, assignee_id, reporter_id, epic_id, cycle_id,
                        forgejo_repo, forgejo_number, created_at, updated_at,
                        milestone, provider, alt_provider, alt_repo, alt_number)
SELECT id, key, project_id, title, body, status, priority, type,
       estimate, assignee_id, reporter_id, epic_id, cycle_id,
       forgejo_repo, forgejo_number, created_at, updated_at,
       milestone, provider, NULL, NULL, NULL
FROM issues;

-- Rename-swap. Modern SQLite rewrites child FK references to the new
-- name (issues_old) on rename, and sqlx always runs migrations in a
-- transaction (FK toggles are no-ops there), so repair the child
-- definitions in sqlite_master directly (writable_schema), then drop.
ALTER TABLE issues RENAME TO issues_old;
ALTER TABLE issues_new RENAME TO issues;
PRAGMA writable_schema = ON;
UPDATE sqlite_master
SET sql = replace(sql, '"issues_old"', '"issues"')
WHERE type = 'table' AND name != 'issues_old' AND sql LIKE '%issues_old%';
PRAGMA writable_schema = OFF;
-- The writable_schema repair does not refresh this connection's in-memory
-- schema (child FKs still point at the dropped issues_old there, and the
-- DROP's implicit DELETE would cascade through them on a populated DB).
-- Bumping schema_version forces a reload on next prepare, so the DROP
-- below sees the repaired FKs and deletes nothing else.
PRAGMA schema_version = 987654321;
DROP TABLE issues_old;

CREATE UNIQUE INDEX idx_issues_alt_ref ON issues(alt_provider, alt_repo, alt_number);
CREATE INDEX idx_issues_project ON issues(project_id);
CREATE INDEX idx_issues_status ON issues(status);
CREATE INDEX idx_issues_cycle ON issues(cycle_id);
CREATE INDEX idx_issues_epic ON issues(epic_id);
CREATE INDEX idx_issues_status_updated_at ON issues(status, updated_at DESC, id DESC);
CREATE INDEX idx_issues_updated_at ON issues(updated_at DESC, id DESC);

CREATE TRIGGER issues_enum_insert BEFORE INSERT ON issues
WHEN NEW.status NOT IN ('backlog', 'todo', 'doing', 'review', 'done') OR NEW.priority NOT IN ('none', 'low', 'medium', 'high', 'urgent') OR NEW.type NOT IN ('issue', 'pr') OR NEW.provider NOT IN ('forgejo', 'github')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in issues');
END;

CREATE TRIGGER issues_enum_update BEFORE UPDATE OF status, priority, type, provider ON issues
WHEN NEW.status NOT IN ('backlog', 'todo', 'doing', 'review', 'done') OR NEW.priority NOT IN ('none', 'low', 'medium', 'high', 'urgent') OR NEW.type NOT IN ('issue', 'pr') OR NEW.provider NOT IN ('forgejo', 'github')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in issues');
END;

