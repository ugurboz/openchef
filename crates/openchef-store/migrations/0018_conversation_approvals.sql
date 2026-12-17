-- Chef's own requests (D-089): Chef has no task, so a request it makes while the user
-- is present belongs to the conversation the user spoke in. Exactly one of `task_id`
-- and `conversation_id` is set. Rebuilt with foreign keys off by the migration
-- runner, which then checks them.
CREATE TABLE approvals_new (
    id              INTEGER PRIMARY KEY,
    task_id         TEXT REFERENCES tasks (id) ON DELETE CASCADE,
    conversation_id INTEGER REFERENCES conversations (id) ON DELETE CASCADE,
    attempt_id      INTEGER REFERENCES attempts (id) ON DELETE SET NULL,
    agent           TEXT NOT NULL,
    kind            TEXT NOT NULL CHECK (kind IN ('command', 'file_change', 'tool', 'mode_change', 'question')),
    status          TEXT NOT NULL CHECK (status IN (
                        'pending', 'allowed', 'denied', 'answered', 'expired', 'withdrawn',
                        'deferred', 'rejected')),
    tool            TEXT,
    summary         TEXT NOT NULL,
    options         TEXT NOT NULL DEFAULT '[]', -- JSON array of strings
    request         TEXT,                       -- the normalized request as JSON, for audit
    answer          TEXT,
    decided_by      TEXT CHECK (decided_by IN ('user', 'timeout', 'daemon', 'unattended', 'chef')),
    created_at      TEXT NOT NULL,
    expires_at      TEXT NOT NULL,
    decided_at      TEXT,
    chef            INTEGER NOT NULL DEFAULT 0 CHECK (chef IN (0, 1)),
    resume          TEXT CHECK (resume IN ('queued', 'finished', 'cancelled')),
    resume_from     TEXT CHECK (resume_from IN ('done', 'needs_attention', 'failed')),
    resume_reason   TEXT,
    CHECK ((task_id IS NULL) <> (conversation_id IS NULL)),
    CHECK ((status = 'pending') = (decided_by IS NULL)),
    CHECK ((status = 'pending') = (decided_at IS NULL))
) STRICT;

INSERT INTO approvals_new (id, task_id, attempt_id, agent, kind, status, tool, summary, options,
                           request, answer, decided_by, created_at, expires_at, decided_at,
                           chef, resume, resume_from, resume_reason)
SELECT id, task_id, attempt_id, agent, kind, status, tool, summary, options, request, answer,
       decided_by, created_at, expires_at, decided_at, chef, resume, resume_from, resume_reason
FROM approvals;

DROP TABLE approvals;
ALTER TABLE approvals_new RENAME TO approvals;

CREATE INDEX approvals_pending ON approvals (created_at) WHERE status = 'pending';
CREATE INDEX approvals_deferred ON approvals (created_at) WHERE status = 'deferred';
CREATE INDEX approvals_task ON approvals (task_id, id);
CREATE INDEX approvals_conversation ON approvals (conversation_id, id) WHERE conversation_id IS NOT NULL;
CREATE UNIQUE INDEX approvals_resume ON approvals (task_id) WHERE resume = 'queued';
