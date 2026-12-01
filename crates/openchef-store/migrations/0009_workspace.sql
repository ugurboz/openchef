-- General use (D-049): a task works in a git repository, a folder tracked by a private
-- shadow repository, or a plain folder too big to track. Existing tasks are git tasks.
ALTER TABLE tasks ADD COLUMN workspace TEXT NOT NULL DEFAULT 'git' CHECK (workspace IN ('git', 'folder', 'plain'));
