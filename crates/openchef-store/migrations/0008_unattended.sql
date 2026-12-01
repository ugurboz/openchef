-- Unattended mode (D-044): a task flag, and approvals that OpenChef settles while the
-- user is away. A critical request is `deferred` (denied to the agent, open for the
-- user, who later approves it or `rejected`s it); the decider `unattended` marks what
-- the risk classes settled. A deferred request remembers the attempt that asked, so
-- approving it can resume that work (R7.2). Rebuilt with foreign keys off by the
-- migration runner, which then checks them.
ALTER TABLE tasks ADD COLUMN unattended INTEGER NOT NULL DEFAULT 0 CHECK (unattended IN (0, 1));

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
    decided_by TEXT CHECK (decided_by IN ('user', 'timeout', 'daemon', 'unattended')),
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    decided_at TEXT,
    CHECK ((status = 'pending') = (decided_by IS NULL)),
    CHECK ((status = 'pending') = (decided_at IS NULL))
) STRICT;

INSERT INTO approvals_new (id, task_id, agent, kind, status, tool, summary, options, request,
                           answer, decided_by, created_at, expires_at, decided_at)
SELECT id, task_id, agent, kind, status, tool, summary, options, request, answer,
       decided_by, created_at, expires_at, decided_at
FROM approvals;

DROP TABLE approvals;
ALTER TABLE approvals_new RENAME TO approvals;

CREATE INDEX approvals_pending ON approvals (created_at) WHERE status = 'pending';
CREATE INDEX approvals_deferred ON approvals (created_at) WHERE status = 'deferred';
CREATE INDEX approvals_task ON approvals (task_id, id);
