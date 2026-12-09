-- The name Chef gives a conversation (#422), like a chat's title in Claude; NULL
-- until it names it, when the start of the first message stands in.
ALTER TABLE conversations ADD COLUMN name TEXT;
