-- Chef (D-046, R7.C2–C3): the supervising agent settles requests routed to it (`chef`
-- = 1 until it decides or hands them to the user); the decider `chef` marks them, with
-- Chef's reason in `answer`. Rebuilt with foreign keys off by the migration
-- runner, which then checks them.
CREATE TABLE approvals_new (
    id         INTEGER PRIMARY KEY,
    task_id    TEXT NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    attempt_id INTEGER REFERENCES attempts (id) ON DELETE SET NULL,
    agent      TEXT NOT NULL,
    kind       TEXT NOT NULL CHECK (kind IN ('command', 'file_change', 'tool', 'mode_change', 'question')),
    status     TEXT NOT NULL CHECK (status IN (
                   'pending', 'allowed', 'denied', 'answered', 'expired', 'withdrawn',
                   'deferred', 'rejected')),
    tool       TEXT,
    summary    TEXT NOT NULL,
    options    TEXT NOT NULL DEFAULT '[]', -- JSON array of strings
    request    TEXT,                       -- the normalized request as JSON, for audit
    answer     TEXT,
    decided_by TEXT CHECK (decided_by IN ('user', 'timeout', 'daemon', 'unattended', 'chef')),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    decided_at TEXT,
    chef       INTEGER NOT NULL DEFAULT 0 CHECK (chef IN (0, 1)),
    CHECK ((status = 'pending') = (decided_by IS NULL)),
    CHECK ((status = 'pending') = (decided_at IS NULL))
) STRICT;

INSERT INTO approvals_new (id, task_id, attempt_id, agent, kind, status, tool, summary, options,
                           request, answer, decided_by, created_at, expires_at, decided_at)
SELECT id, task_id, attempt_id, agent, kind, status, tool, summary, options, request, answer,
       decided_by, created_at, expires_at, decided_at
FROM approvals;

DROP TABLE approvals;
ALTER TABLE approvals_new RENAME TO approvals;

CREATE INDEX approvals_pending ON approvals (created_at) WHERE status = 'pending';
CREATE INDEX approvals_deferred ON approvals (created_at) WHERE status = 'deferred';
CREATE INDEX approvals_task ON approvals (task_id, id);

-- What Chef did to each task and why (D-046, R7.C4), for `status` and the report.
CREATE TABLE chef_actions (
    id      INTEGER PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    at      TEXT NOT NULL,
    agent   TEXT NOT NULL,
    tool    TEXT NOT NULL,
    message TEXT NOT NULL
) STRICT;

CREATE INDEX chef_actions_task ON chef_actions (task_id, id);
