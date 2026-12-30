-- A chat channel per project (BB-389). Access follows the project's owner and
-- shares, so no member rows are stored for these rooms.

ALTER TABLE chat_rooms ADD COLUMN project_id INTEGER REFERENCES projects(id) ON DELETE CASCADE;

CREATE UNIQUE INDEX idx_chat_room_project ON chat_rooms(project_id) WHERE project_id IS NOT NULL;

-- Projects that are already shared get their channel now. Others get one the
-- first time they are shared. Names people choose never contain an underscore,
-- so the fallback name cannot clash.
INSERT INTO chat_rooms (kind, name, project_id, created_at)
SELECT 'room',
       CASE WHEN EXISTS (SELECT 1 FROM chat_rooms r WHERE r.kind = 'room' AND r.name = lower(p.key))
            THEN lower(p.key) || '_project_' || p.id
            ELSE lower(p.key) END,
       p.id,
       strftime('%Y-%m-%dT%H:%M:%f', 'now') || '000000Z'
FROM projects p
WHERE EXISTS (SELECT 1 FROM project_shares s WHERE s.project_id = p.id);
