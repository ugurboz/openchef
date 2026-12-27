-- Chef's memory (#334): what was learned in a project, as short notes. How agents did
-- and what the user allows is read from attempts, findings and approvals.

-- repo_root is the project as tasks.repo_root stores it. task_id is the task that taught
-- it; without one it is a note about the project that was kept on purpose.
CREATE TABLE lessons (
    id         INTEGER PRIMARY KEY,
    repo_root  TEXT NOT NULL,
    task_id    TEXT REFERENCES tasks (id) ON DELETE CASCADE,
    text       TEXT NOT NULL,
    created_at TEXT NOT NULL
) STRICT;

CREATE INDEX lessons_repo ON lessons (repo_root, created_at);

CREATE VIRTUAL TABLE lessons_fts USING fts5 (text, content = 'lessons', content_rowid = 'id');

-- A lesson is written and deleted, never changed.
CREATE TRIGGER lessons_insert AFTER INSERT ON lessons BEGIN
    INSERT INTO lessons_fts (rowid, text) VALUES (new.id, new.text);
END;

CREATE TRIGGER lessons_delete AFTER DELETE ON lessons BEGIN
    INSERT INTO lessons_fts (lessons_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;

-- "Forget everything": memory does not look at history from before `at`.
CREATE TABLE memory_cutoff (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    at TEXT NOT NULL
) STRICT;
