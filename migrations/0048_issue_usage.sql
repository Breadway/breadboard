-- A session can leave and rejoin an issue. Keep separate intervals, including
-- releases via cleanup paths, rather than spanning the gaps between claims.
CREATE TABLE usage_claim_windows (
    id INTEGER PRIMARY KEY,
    session_id TEXT NOT NULL,
    issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    started TEXT NOT NULL,
    ended TEXT
);
CREATE INDEX usage_windows_session ON usage_claim_windows(session_id, started);
INSERT INTO usage_claim_windows(session_id, issue_id, started, ended)
SELECT s.session_id, s.issue_id, s.first_seen, s.last_seen FROM issue_sessions s
WHERE EXISTS (SELECT 1 FROM handoff_notes h WHERE h.session_id=s.session_id
              AND h.issue_id=s.issue_id AND h.mode='exclusive')
  AND NOT EXISTS (SELECT 1 FROM agent_claims c WHERE c.session_id=s.session_id
                  AND c.issue_id=s.issue_id AND c.mode='exclusive');
INSERT INTO usage_claim_windows(session_id, issue_id, started)
SELECT session_id, issue_id, claimed_at FROM agent_claims
WHERE mode='exclusive' AND session_id IS NOT NULL;

CREATE TRIGGER usage_claim_start AFTER INSERT ON agent_claims
WHEN NEW.mode='exclusive' AND NEW.session_id IS NOT NULL BEGIN
    INSERT INTO usage_claim_windows(session_id, issue_id, started)
    VALUES (NEW.session_id, NEW.issue_id, NEW.claimed_at);
END;
CREATE TRIGGER usage_claim_end AFTER DELETE ON agent_claims
WHEN OLD.mode='exclusive' BEGIN
    UPDATE usage_claim_windows SET ended=strftime('%Y-%m-%dT%H:%M:%fZ','now')
    WHERE session_id=OLD.session_id AND issue_id=OLD.issue_id AND ended IS NULL;
END;
CREATE TRIGGER usage_claim_transfer AFTER UPDATE OF session_id ON agent_claims
WHEN NEW.mode='exclusive' AND OLD.session_id IS NOT NEW.session_id BEGIN
    UPDATE usage_claim_windows SET ended=strftime('%Y-%m-%dT%H:%M:%fZ','now')
    WHERE session_id=OLD.session_id AND issue_id=OLD.issue_id AND ended IS NULL;
    INSERT INTO usage_claim_windows(session_id, issue_id, started)
    SELECT NEW.session_id, NEW.issue_id, strftime('%Y-%m-%dT%H:%M:%fZ','now')
    WHERE NEW.session_id IS NOT NULL;
END;

-- No message text or prompts. Keep request boundaries for context tiers.
CREATE TABLE usage_requests (
    id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, agent_name TEXT,
    provider TEXT, model TEXT NOT NULL, day TEXT NOT NULL, at_ms INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL,
    reasoning_tokens INTEGER NOT NULL, cache_read_tokens INTEGER NOT NULL,
    cache_write_tokens INTEGER NOT NULL, cost REAL NOT NULL
);
CREATE INDEX usage_requests_session ON usage_requests(session_id, at_ms);
CREATE INDEX usage_windows_issue ON usage_claim_windows(issue_id, session_id);
