-- The task whose change this one brings in after a merge conflict: that task is merged
-- once this one is, although its own branch never is.
ALTER TABLE tasks ADD COLUMN combines TEXT;
