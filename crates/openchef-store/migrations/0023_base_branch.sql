-- The branch the user had open when the task's work began (D-110): its result lands
-- there, not on whatever branch is open when it is merged.
ALTER TABLE tasks ADD COLUMN base_branch TEXT;
