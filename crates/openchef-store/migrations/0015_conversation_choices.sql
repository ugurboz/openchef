-- The user's choices in a conversation (D-070: agent, mode, importance, permission
-- mode), as JSON, so `openchef --continue` and `/resume` bring them back.
ALTER TABLE conversations ADD COLUMN choices TEXT NOT NULL DEFAULT '{}';
