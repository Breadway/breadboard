-- A credential carries a principal kind (BB-258).
--
-- Before this migration every API token resolved only to a users row, so an
-- agent process holding the operator's token was indistinguishable from the
-- operator. The approvals server refused a decision that presented an
-- agent_name in the request body, but the same caller could simply omit the
-- field and approve its own ask. The principal now lives on the credential:
-- session cookies are human by construction (interactive web sign-in), the
-- device flow mints human tokens explicitly, and agent tokens are minted per
-- agent identity through POST /api/auth/agent-tokens. Operator-only actions
-- (approval decisions and freeze creation) require the human principal
-- regardless of what the request body presents.
--
-- Existing tokens default to 'agent', the fail-closed choice: the shared
-- token that every MCP process has been reading becomes an agent credential
-- on deploy, so it keeps working for agent surfaces but can no longer record
-- a human decision. A human who needs a bearer credential runs the device
-- flow again, which mints an explicit human token.
--
-- principal_agent_name records which agent identity an agent token was minted
-- for. It is audit context, not a per-request identity check.
--
-- decided_by_token_id / decided_by_principal and the matching freeze columns
-- record which credential made an operator-only change, so a decision can be
-- attributed to the credential that recorded it. Session-cookie decisions
-- record the human principal with a NULL token id.

ALTER TABLE api_tokens ADD COLUMN principal_kind TEXT NOT NULL DEFAULT 'agent'
    CHECK (principal_kind IN ('human', 'agent'));
ALTER TABLE api_tokens ADD COLUMN principal_agent_name TEXT;

ALTER TABLE approval_asks ADD COLUMN decided_by_token_id INTEGER REFERENCES api_tokens(id) ON DELETE SET NULL;
ALTER TABLE approval_asks ADD COLUMN decided_by_principal TEXT
    CHECK (decided_by_principal IS NULL OR decided_by_principal IN ('human', 'agent'));

ALTER TABLE maintenance_freezes ADD COLUMN created_by_token_id INTEGER REFERENCES api_tokens(id) ON DELETE SET NULL;
ALTER TABLE maintenance_freezes ADD COLUMN created_by_principal TEXT
    CHECK (created_by_principal IS NULL OR created_by_principal IN ('human', 'agent'));
