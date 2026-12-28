-- The earlier steps whose result a step needs (their numbers): in team mode it waits for
-- them, also when it shares no file with them.
ALTER TABLE steps ADD COLUMN builds_on TEXT NOT NULL DEFAULT '[]';
