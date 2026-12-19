-- Per-session source watermarks for the OpenCode usage importer (BB-328).
--
-- The importer stores the source state it last imported for each mapped
-- session so unchanged sessions are skipped instead of re-read and rewritten
-- on every interval. Keyed by source path so switching databases re-imports.

CREATE TABLE usage_import_watermarks (
    source      TEXT NOT NULL,
    session_id  TEXT NOT NULL,
    agent_name  TEXT NOT NULL,
    watermark   TEXT NOT NULL,
    imported_at TEXT NOT NULL,
    PRIMARY KEY (source, session_id)
);
