-- Schema hygiene: drop dead kill columns, enforce enum values, and normalize
-- stored timestamps to one canonical format.
--
-- SQLite cannot add a CHECK constraint to an existing table without rebuilding
-- it, and rebuilding `issues` would touch every table that references it. The
-- triggers below enforce the same enum invariant for inserts and updates on
-- the core synced/row-converted columns without a table rebuild. New tables
-- should still declare CHECK constraints inline as the newer migrations do.
--
-- Timestamp normalization updates every RFC3339 column to fixed millisecond
-- precision UTC with a trailing `Z` (`%Y-%m-%dT%H:%M:%fZ`), matching new
-- writes from `timestamps::now()`. Mixed `+00:00` / `Z` and variable fractional
-- digits misorder same-second values under lexical ORDER BY and range checks.
-- Invalid values are preserved as-is rather than nulled.

-- 0017 kill columns: kill became removal in 0020, so the tombstone columns are
-- dead weight. Drop the index first, then the columns.
DROP INDEX IF EXISTS idx_agent_sessions_killed;
ALTER TABLE agent_sessions DROP COLUMN killed;
ALTER TABLE agent_sessions DROP COLUMN killed_by;
ALTER TABLE agent_sessions DROP COLUMN killed_at;

-- Enum guards. Each table gets an insert and an update trigger; the update
-- trigger only runs when one of the guarded columns is mentioned.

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

CREATE TRIGGER issue_links_enum_insert BEFORE INSERT ON issue_links
WHEN NEW.kind NOT IN ('blocks', 'blocked-by', 'relates-to', 'closes', 'closed-by')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in issue_links');
END;

CREATE TRIGGER issue_links_enum_update BEFORE UPDATE OF kind ON issue_links
WHEN NEW.kind NOT IN ('blocks', 'blocked-by', 'relates-to', 'closes', 'closed-by')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in issue_links');
END;

CREATE TRIGGER notifications_enum_insert BEFORE INSERT ON notifications
WHEN NEW.kind NOT IN ('assigned', 'mention', 'cycle_started', 'cycle_ended', 'review', 'digest')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in notifications');
END;

CREATE TRIGGER notifications_enum_update BEFORE UPDATE OF kind ON notifications
WHEN NEW.kind NOT IN ('assigned', 'mention', 'cycle_started', 'cycle_ended', 'review', 'digest')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in notifications');
END;

CREATE TRIGGER sync_log_enum_insert BEFORE INSERT ON sync_log
WHEN NEW.source NOT IN ('breadboard', 'forgejo_webhook', 'forgejo_reconcile')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in sync_log');
END;

CREATE TRIGGER sync_log_enum_update BEFORE UPDATE OF source ON sync_log
WHEN NEW.source NOT IN ('breadboard', 'forgejo_webhook', 'forgejo_reconcile')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in sync_log');
END;

CREATE TRIGGER agent_claims_enum_insert BEFORE INSERT ON agent_claims
WHEN NEW.mode NOT IN ('exclusive', 'intent') OR NEW.state NOT IN ('planned', 'implementing', 'awaiting-review', 'reworking', 'awaiting-ci', 'awaiting-merge', 'verifying', 'blocked', 'needs-user', 'done') OR NEW.board_status NOT IN ('backlog', 'todo', 'doing', 'review', 'done')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in agent_claims');
END;

CREATE TRIGGER agent_claims_enum_update BEFORE UPDATE OF mode, state, board_status ON agent_claims
WHEN NEW.mode NOT IN ('exclusive', 'intent') OR NEW.state NOT IN ('planned', 'implementing', 'awaiting-review', 'reworking', 'awaiting-ci', 'awaiting-merge', 'verifying', 'blocked', 'needs-user', 'done') OR NEW.board_status NOT IN ('backlog', 'todo', 'doing', 'review', 'done')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in agent_claims');
END;

CREATE TRIGGER projects_enum_insert BEFORE INSERT ON projects
WHEN NEW.provider NOT IN ('forgejo', 'github')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in projects');
END;

CREATE TRIGGER projects_enum_update BEFORE UPDATE OF provider ON projects
WHEN NEW.provider NOT IN ('forgejo', 'github')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in projects');
END;

CREATE TRIGGER repo_sync_state_enum_insert BEFORE INSERT ON repo_sync_state
WHEN NEW.provider NOT IN ('forgejo', 'github')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in repo_sync_state');
END;

CREATE TRIGGER repo_sync_state_enum_update BEFORE UPDATE OF provider ON repo_sync_state
WHEN NEW.provider NOT IN ('forgejo', 'github')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in repo_sync_state');
END;

CREATE TRIGGER handoff_notes_enum_insert BEFORE INSERT ON handoff_notes
WHEN NEW.mode NOT IN ('exclusive', 'intent') OR NEW.state NOT IN ('planned', 'implementing', 'awaiting-review', 'reworking', 'awaiting-ci', 'awaiting-merge', 'verifying', 'blocked', 'needs-user', 'done')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in handoff_notes');
END;

CREATE TRIGGER handoff_notes_enum_update BEFORE UPDATE OF mode, state ON handoff_notes
WHEN NEW.mode NOT IN ('exclusive', 'intent') OR NEW.state NOT IN ('planned', 'implementing', 'awaiting-review', 'reworking', 'awaiting-ci', 'awaiting-merge', 'verifying', 'blocked', 'needs-user', 'done')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in handoff_notes');
END;

CREATE TRIGGER issue_sessions_enum_insert BEFORE INSERT ON issue_sessions
WHEN NEW.last_state IS NOT NULL AND NEW.last_state NOT IN ('planned', 'implementing', 'awaiting-review', 'reworking', 'awaiting-ci', 'awaiting-merge', 'verifying', 'blocked', 'needs-user', 'done')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in issue_sessions');
END;

CREATE TRIGGER issue_sessions_enum_update BEFORE UPDATE OF last_state ON issue_sessions
WHEN NEW.last_state IS NOT NULL AND NEW.last_state NOT IN ('planned', 'implementing', 'awaiting-review', 'reworking', 'awaiting-ci', 'awaiting-merge', 'verifying', 'blocked', 'needs-user', 'done')
BEGIN
    SELECT RAISE(ABORT, 'invalid enum value in issue_sessions');
END;

-- issue_artifacts rows are immutable by trigger (0021); the normalization
-- updates below must bypass it, so drop and recreate it around them.
DROP TRIGGER IF EXISTS issue_artifacts_immutable;

-- Normalize stored RFC3339 timestamps to fixed-width UTC with Z.

UPDATE agent_claims SET claimed_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', claimed_at) || '000000Z', claimed_at) WHERE claimed_at IS NOT NULL;

UPDATE agent_claims SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE agent_claims SET last_heartbeat = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_heartbeat) || '000000Z', last_heartbeat) WHERE last_heartbeat IS NOT NULL;

UPDATE agent_events SET at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', at) || '000000Z', at) WHERE at IS NOT NULL;

UPDATE agent_hidden SET hidden_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', hidden_at) || '000000Z', hidden_at) WHERE hidden_at IS NOT NULL;

UPDATE agent_launches SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE agent_launches SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE agent_name_conflicts SET first_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', first_seen) || '000000Z', first_seen) WHERE first_seen IS NOT NULL;

UPDATE agent_name_conflicts SET last_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_seen) || '000000Z', last_seen) WHERE last_seen IS NOT NULL;

UPDATE agent_name_conflicts SET recorded_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', recorded_at) || '000000Z', recorded_at) WHERE recorded_at IS NOT NULL;

UPDATE agent_profiles SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE agent_removals SET removed_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', removed_at) || '000000Z', removed_at) WHERE removed_at IS NOT NULL;

UPDATE agent_session_conflicts SET recorded_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', recorded_at) || '000000Z', recorded_at) WHERE recorded_at IS NOT NULL;

UPDATE agent_sessions SET first_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', first_seen) || '000000Z', first_seen) WHERE first_seen IS NOT NULL;

UPDATE agent_sessions SET last_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_seen) || '000000Z', last_seen) WHERE last_seen IS NOT NULL;

UPDATE agent_sessions SET paused_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', paused_at) || '000000Z', paused_at) WHERE paused_at IS NOT NULL;

UPDATE agent_sessions SET pinned_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', pinned_at) || '000000Z', pinned_at) WHERE pinned_at IS NOT NULL;

UPDATE api_tokens SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE api_tokens SET last_used = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_used) || '000000Z', last_used) WHERE last_used IS NOT NULL;

UPDATE approval_agent_reads SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE approval_asks SET expires_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', expires_at) || '000000Z', expires_at) WHERE expires_at IS NOT NULL;

UPDATE approval_asks SET decided_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', decided_at) || '000000Z', decided_at) WHERE decided_at IS NOT NULL;

UPDATE approval_asks SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE approval_asks SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE approval_attachments SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE approval_events SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE approval_notifications SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE approval_reads SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE automation_runs SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE automation_runs SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE automation_settings SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE chat_messages SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE chat_messages SET deleted_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', deleted_at) || '000000Z', deleted_at) WHERE deleted_at IS NOT NULL;

UPDATE chat_messages SET compacted_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', compacted_at) || '000000Z', compacted_at) WHERE compacted_at IS NOT NULL;

UPDATE chat_push_subs SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE chat_pushes SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE chat_reads SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE chat_rooms SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE chat_uploads SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE comments SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE comments SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE commit_attribution SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE commit_attribution SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE device_codes SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE device_codes SET expires_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', expires_at) || '000000Z', expires_at) WHERE expires_at IS NOT NULL;

UPDATE epics SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE epics SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE github_installations SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE github_installations SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE handoff_notes SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE identities SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE identities SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE issue_artifacts SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE issue_artifacts SET expires_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', expires_at) || '000000Z', expires_at) WHERE expires_at IS NOT NULL;

UPDATE issue_dispatches SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE issue_dispatches SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE issue_sessions SET first_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', first_seen) || '000000Z', first_seen) WHERE first_seen IS NOT NULL;

UPDATE issue_sessions SET last_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_seen) || '000000Z', last_seen) WHERE last_seen IS NOT NULL;

UPDATE issues SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE issues SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE maintenance_freezes SET starts_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', starts_at) || '000000Z', starts_at) WHERE starts_at IS NOT NULL;

UPDATE maintenance_freezes SET ends_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', ends_at) || '000000Z', ends_at) WHERE ends_at IS NOT NULL;

UPDATE maintenance_freezes SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE maintenance_windows SET starts_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', starts_at) || '000000Z', starts_at) WHERE starts_at IS NOT NULL;

UPDATE maintenance_windows SET ends_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', ends_at) || '000000Z', ends_at) WHERE ends_at IS NOT NULL;

UPDATE maintenance_windows SET decided_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', decided_at) || '000000Z', decided_at) WHERE decided_at IS NOT NULL;

UPDATE maintenance_windows SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE maintenance_windows SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE notification_prefs SET last_digest_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_digest_at) || '000000Z', last_digest_at) WHERE last_digest_at IS NOT NULL;

UPDATE notifications SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE project_shares SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE repo_sync_state SET last_synced_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_synced_at) || '000000Z', last_synced_at) WHERE last_synced_at IS NOT NULL;

UPDATE review_requests SET requested_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', requested_at) || '000000Z', requested_at) WHERE requested_at IS NOT NULL;

UPDATE review_requests SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE review_requests SET responded_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', responded_at) || '000000Z', responded_at) WHERE responded_at IS NOT NULL;

UPDATE review_requests SET escalated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', escalated_at) || '000000Z', escalated_at) WHERE escalated_at IS NOT NULL;

UPDATE sessions SET created_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', created_at) || '000000Z', created_at) WHERE created_at IS NOT NULL;

UPDATE sessions SET expires_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', expires_at) || '000000Z', expires_at) WHERE expires_at IS NOT NULL;

UPDATE usage_issue_links SET first_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', first_seen) || '000000Z', first_seen) WHERE first_seen IS NOT NULL;

UPDATE usage_issue_links SET last_seen = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', last_seen) || '000000Z', last_seen) WHERE last_seen IS NOT NULL;

UPDATE usage_sessions SET imported_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', imported_at) || '000000Z', imported_at) WHERE imported_at IS NOT NULL;

UPDATE usage_settings SET updated_at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', updated_at) || '000000Z', updated_at) WHERE updated_at IS NOT NULL;

UPDATE sync_log SET at = COALESCE(strftime('%Y-%m-%dT%H:%M:%f', at) || '000000Z', at) WHERE at IS NOT NULL;

CREATE TRIGGER issue_artifacts_immutable
BEFORE UPDATE ON issue_artifacts
BEGIN
    SELECT RAISE(ABORT, 'issue_artifacts rows are immutable');
END;

