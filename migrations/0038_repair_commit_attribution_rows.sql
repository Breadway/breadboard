-- Repair the two further commit attributions written under the same borrowed
-- session that migration 0031 repaired for row 3 (BB-225, root cause BB-196).
--
-- A shared breadboard MCP process used to send a session id captured at
-- startup, so record_commit attached commits to another conversation's agent
-- and session. Migration 0031 corrected row 3 only. Rows 4 and 5 carry the
-- same stolen session (ses_e3af688a2ffeVHhZrE50ZBqNu6) and the same borrowed
-- orchestrator (study steward):
--
--   id 4  Breadway/breadboard  9919ea3baf22b511b1f5a29ada7c9b6eababc8b1
--         BB-198, recorded as ciabatta captain
--   id 5  Breadway/breadboard  0d4f7cfe7112867e39f7ce8e340d23da65102c7b
--         BB-206, recorded as crumb cartographer
--
-- The real author is established from the claim record, not guessed. On
-- 2026-11-10 the exclusive claims for BB-206 (10:34:25Z), BB-198 (10:34:28Z)
-- and BB-199 (10:35:21Z) were all taken by buttered crumpet within one
-- minute, and the three commits were recorded at 11:03:58Z (BB-199, row 3),
-- 11:08:10Z (BB-198) and 11:23:24Z (BB-206) with no intervening claim on
-- BB-198 or BB-206. Row 3 was repaired by 0031 to buttered crumpet on
-- ses_e3afa697affepTJpGLIu9XZcvz, the session this claim batch ran from, so
-- rows 4 and 5 correct to that same agent and session. The borrowed study
-- steward orchestrator is cleared, and the model and provider already on
-- each row stay.
--
-- Each update matches every identifying field of the known bad row, not just
-- its id, so it can never rewrite an unrelated record with the same row id on
-- another database. This is the 0031 pattern applied to the remaining rows.

UPDATE commit_attribution
   SET agent_name = 'buttered crumpet',
       session_id = 'ses_e3afa697affepTJpGLIu9XZcvz',
       orchestrator = NULL,
       orchestrator_session_id = NULL,
       updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
 WHERE id = 4
   AND repo = 'Breadway/breadboard'
   AND sha = '9919ea3baf22b511b1f5a29ada7c9b6eababc8b1'
   AND agent_name = 'ciabatta captain'
   AND session_id = 'ses_e3af688a2ffeVHhZrE50ZBqNu6';

UPDATE commit_attribution
   SET agent_name = 'buttered crumpet',
       session_id = 'ses_e3afa697affepTJpGLIu9XZcvz',
       orchestrator = NULL,
       orchestrator_session_id = NULL,
       updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
 WHERE id = 5
   AND repo = 'Breadway/breadboard'
   AND sha = '0d4f7cfe7112867e39f7ce8e340d23da65102c7b'
   AND agent_name = 'crumb cartographer'
   AND session_id = 'ses_e3af688a2ffeVHhZrE50ZBqNu6';

-- The activity timeline is written from the same attribution, so leaving it
-- on the old names would keep the drawer lying after the rows are corrected.
UPDATE sync_log
   SET new_value = replace(new_value, 'by ciabatta captain', 'by buttered crumpet')
 WHERE field = 'commit'
   AND issue_id = (SELECT id FROM issues WHERE key = 'BB-198')
   AND new_value LIKE '%9919ea3baf%'
   AND new_value LIKE '%by ciabatta captain%';

UPDATE sync_log
   SET new_value = replace(new_value, 'by crumb cartographer', 'by buttered crumpet')
 WHERE field = 'commit'
   AND issue_id = (SELECT id FROM issues WHERE key = 'BB-206')
   AND new_value LIKE '%0d4f7cfe71%'
   AND new_value LIKE '%by crumb cartographer%';
