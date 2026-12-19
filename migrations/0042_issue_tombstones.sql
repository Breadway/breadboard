-- Tombstones for locally deleted issues. A locally deleted synced card records
-- its remote ref so later webhooks, reconcile passes, or a repo re-add cannot
-- resurrect it. Remote-side deletions purge the local row without a tombstone
-- so a restored remote issue can be imported again.

CREATE TABLE issue_tombstones (
    key            TEXT    PRIMARY KEY,
    provider       TEXT    NOT NULL,
    forgejo_repo   TEXT,
    forgejo_number INTEGER,
    deleted_at     TEXT    NOT NULL
);

CREATE INDEX idx_issue_tombstones_ref
    ON issue_tombstones (provider, forgejo_repo, forgejo_number);
