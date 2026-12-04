-- GitHub sign-in, GitHub App sync, and project sharing.
--
-- Identity is no longer Forgejo-only. Existing users keep their `forgejo_id`
-- column (used by Forgejo assignee mapping) and are copied into `identities`.
-- A GitHub-only user gets a synthetic negative forgejo_id so old SQL keeps
-- working, while `identities` is the source of truth for sign-in.
--
-- Projects gain an owner and a visibility. Existing projects are public and
-- owned by the oldest user, so current readers keep access. New projects are
-- private by default and readers must be the owner or a project member.

CREATE TABLE identities (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider    TEXT    NOT NULL,              -- forgejo | github
    external_id TEXT    NOT NULL,              -- provider's numeric account id
    login       TEXT    NOT NULL,
    avatar_url  TEXT,
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    UNIQUE (provider, external_id),
    UNIQUE (user_id, provider)
);

CREATE INDEX idx_identities_login ON identities(provider, login);

INSERT INTO identities (user_id, provider, external_id, login, avatar_url, created_at, updated_at)
SELECT id, 'forgejo', CAST(forgejo_id AS TEXT), login, avatar_url, datetime('now'), datetime('now')
FROM users;

CREATE TABLE github_installations (
    installation_id INTEGER PRIMARY KEY,
    account_id      INTEGER NOT NULL,
    account_login   TEXT    NOT NULL,
    account_type    TEXT    NOT NULL DEFAULT 'User',
    user_id         INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL
);

CREATE INDEX idx_github_installations_user ON github_installations(user_id);

ALTER TABLE projects ADD COLUMN provider TEXT NOT NULL DEFAULT 'forgejo';
ALTER TABLE projects ADD COLUMN owner_id INTEGER REFERENCES users(id) ON DELETE SET NULL;
ALTER TABLE projects ADD COLUMN visibility TEXT NOT NULL DEFAULT 'public';

-- Legacy projects stay readable by everyone and become editable by the oldest
-- account, which is the human owner on a single-user instance.
UPDATE projects
SET owner_id = (SELECT MIN(id) FROM users)
WHERE owner_id IS NULL;

CREATE INDEX idx_projects_owner ON projects(owner_id);

CREATE TABLE project_shares (
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role       TEXT    NOT NULL DEFAULT 'viewer',   -- editor | viewer
    created_at TEXT    NOT NULL,
    PRIMARY KEY (project_id, user_id)
);

CREATE INDEX idx_project_shares_user ON project_shares(user_id);

ALTER TABLE issues ADD COLUMN provider TEXT NOT NULL DEFAULT 'forgejo';

-- repo_sync_state had a single-column key. Rebuild it so the same owner/name
-- can exist on both hosts under one breadboard.
ALTER TABLE repo_sync_state ADD COLUMN provider TEXT NOT NULL DEFAULT 'forgejo';

CREATE TABLE repo_sync_state_new (
    provider       TEXT    NOT NULL,
    forgejo_repo   TEXT    NOT NULL,
    last_synced_at TEXT,
    enabled        INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (provider, forgejo_repo)
);

INSERT INTO repo_sync_state_new (provider, forgejo_repo, last_synced_at, enabled)
SELECT provider, forgejo_repo, last_synced_at, enabled FROM repo_sync_state;

DROP TABLE repo_sync_state;
ALTER TABLE repo_sync_state_new RENAME TO repo_sync_state;
