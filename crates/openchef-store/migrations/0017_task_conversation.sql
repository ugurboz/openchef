-- The conversation a task was started from (Chef's `start_task`): a note on its plan
-- goes back there (#446). None for tasks the user started from the CLI.
ALTER TABLE tasks ADD COLUMN conversation_id INTEGER;
