-- The office (R7.O1, D-059): the user talks to Chef in conversations, one or more per
-- project folder. `folder` is the project's root as tasks record it (`tasks.repo_root`).
CREATE TABLE conversations (
    id         INTEGER PRIMARY KEY,
    folder     TEXT NOT NULL,
    title      TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
) STRICT;

CREATE INDEX conversations_folder ON conversations (folder, updated_at);

CREATE TABLE messages (
    id              INTEGER PRIMARY KEY,
    conversation_id INTEGER NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    role            TEXT NOT NULL CHECK (role IN ('user', 'chef')),
    text            TEXT NOT NULL,
    tasks           TEXT NOT NULL DEFAULT '[]', -- JSON array of task ids the message is about
    at              TEXT NOT NULL
) STRICT;

CREATE INDEX messages_conversation ON messages (conversation_id, id);
