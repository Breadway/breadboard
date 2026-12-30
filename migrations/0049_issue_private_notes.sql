-- Text about an issue that must not leave breadboard. It has its own table,
-- so nothing that reads, syncs or logs issues can take it along by accident.
CREATE TABLE issue_private_notes (
    issue_id   INTEGER PRIMARY KEY REFERENCES issues(id) ON DELETE CASCADE,
    body       TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
