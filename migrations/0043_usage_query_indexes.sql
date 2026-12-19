-- Indexes for usage summary and agent resolution queries (BB-330).
--
-- Summaries filter and group usage rows by session and day, and resolution
-- looks up the newest session row or claim for a session id. These covering
-- orderings keep both paths index-only instead of scanning.

CREATE INDEX idx_usage_sessions_session_day ON usage_sessions(session_id, day);
CREATE INDEX idx_agent_sessions_resolution
    ON agent_sessions(session_id, last_seen DESC, agent_name ASC);
CREATE INDEX idx_agent_claims_resolution
    ON agent_claims(session_id, last_heartbeat DESC, agent_name ASC);
