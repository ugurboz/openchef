-- The CLI (or agent) the user's request names for this step ("the server by Codex");
-- NULL when it names none.
ALTER TABLE steps ADD COLUMN cli TEXT;
