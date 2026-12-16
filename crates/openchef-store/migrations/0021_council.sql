-- A council task (D-101): every CLI plans, one anonymous debate round, Chef picks.
ALTER TABLE tasks ADD COLUMN council INTEGER NOT NULL DEFAULT 0;

-- Every member's plan of a council, its score and critique.
CREATE TABLE council_plans (
    task_id    TEXT    NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    label      TEXT    NOT NULL,
    attempt_id INTEGER NOT NULL,
    agent      TEXT    NOT NULL,
    runtime    TEXT    NOT NULL,
    model      TEXT    NOT NULL,
    plan       TEXT    NOT NULL,
    score      INTEGER NOT NULL,
    chosen     INTEGER NOT NULL,
    ranking    TEXT,
    critique   TEXT,
    created_at TEXT    NOT NULL,
    PRIMARY KEY (task_id, label)
);
