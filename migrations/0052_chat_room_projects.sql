-- A channel can cover more than one project after channels are merged.
-- chat_rooms.project_id stays as the primary project for older clients; this
-- table is the source of truth for access and for routing new messages.
CREATE TABLE chat_room_projects (
    room_id    INTEGER NOT NULL REFERENCES chat_rooms(id) ON DELETE CASCADE,
    project_id INTEGER NOT NULL UNIQUE REFERENCES projects(id) ON DELETE CASCADE,
    PRIMARY KEY (room_id, project_id)
);

INSERT INTO chat_room_projects (room_id, project_id)
SELECT id, project_id FROM chat_rooms WHERE project_id IS NOT NULL;
