-- Invite links (BB-390). A link adds one person to a project. Only a hash of
-- its secret is stored, so a copy of the database cannot be used to join.

CREATE TABLE project_invites (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    role       TEXT    NOT NULL CHECK (role IN ('editor', 'viewer')),
    token_hash TEXT    NOT NULL UNIQUE,
    created_by INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TEXT    NOT NULL,
    expires_at TEXT    NOT NULL,
    revoked_at TEXT,
    used_at    TEXT,
    used_by    INTEGER REFERENCES users(id) ON DELETE SET NULL
);

CREATE INDEX idx_project_invites_project ON project_invites(project_id);
