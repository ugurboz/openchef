-- The user asked to be asked before this task is merged; it holds with merge = auto too.
ALTER TABLE tasks ADD COLUMN ask_first INTEGER NOT NULL DEFAULT 0;
