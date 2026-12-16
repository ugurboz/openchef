-- What a task's work needs its agent to take in beyond text (D-096), as a
-- comma-separated list of capabilities (`audio,image`). None needs nothing.
ALTER TABLE tasks ADD COLUMN needs TEXT;
