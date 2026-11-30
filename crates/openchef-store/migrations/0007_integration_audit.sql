-- The integration audit (§7.5 phase 5, D-042). A plan keeps at most 7 steps; the audit
-- may append one fix step, so step numbers go up to 8. Findings record which phase
-- raised them, and a task records its audit so a restart never audits twice. Changing
-- a CHECK means rebuilding the table (foreign keys are off during migrations).

CREATE TABLE steps_new (
    task_id         TEXT NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    idx             INTEGER NOT NULL CHECK (idx BETWEEN 1 AND 8),
    title           TEXT NOT NULL,
    prompt          TEXT NOT NULL,
    files           TEXT NOT NULL DEFAULT '[]', -- JSON array of strings
    verify          TEXT,
    importance      TEXT NOT NULL CHECK (importance IN ('low', 'normal', 'high', 'critical')),
    status          TEXT NOT NULL CHECK (status IN ('pending', 'running', 'verified', 'failed')),
    retries         INTEGER NOT NULL DEFAULT 0 CHECK (retries >= 0),
    verified_commit TEXT,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (task_id, idx)
) STRICT;
INSERT INTO steps_new SELECT * FROM steps;
DROP TABLE steps;
ALTER TABLE steps_new RENAME TO steps;

CREATE TABLE attempts_new (
    id         INTEGER PRIMARY KEY,
    task_id    TEXT NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    step_idx   INTEGER NOT NULL CHECK (step_idx BETWEEN 0 AND 8),
    role       TEXT NOT NULL DEFAULT 'implement' CHECK (role IN (
                   'implement', 'plan', 'review', 'council', 'arbiter', 'audit')),
    agent      TEXT NOT NULL,
    runtime    TEXT NOT NULL,
    model      TEXT,
    pool       TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN (
                   'running', 'succeeded', 'failed_over', 'failed', 'interrupted', 'cancelled')),
    outcome    TEXT,
    started_at TEXT NOT NULL,
    ended_at   TEXT,
    CHECK ((role IN ('plan', 'council', 'audit')) = (step_idx = 0))
) STRICT;
INSERT INTO attempts_new (id, task_id, step_idx, role, agent, runtime, model, pool, status,
                          outcome, started_at, ended_at)
SELECT id, task_id, step_idx, role, agent, runtime, model, pool, status, outcome,
       started_at, ended_at
FROM attempts;
DROP TABLE attempts;
ALTER TABLE attempts_new RENAME TO attempts;
CREATE INDEX attempts_step ON attempts (task_id, step_idx);
CREATE UNIQUE INDEX attempts_one_running ON attempts (task_id, step_idx, role)
    WHERE status = 'running' AND role <> 'council';
CREATE UNIQUE INDEX attempts_one_critic_running ON attempts (task_id, step_idx, agent)
    WHERE status = 'running' AND role = 'council';

CREATE TABLE findings_new (
    id          INTEGER PRIMARY KEY,
    task_id     TEXT NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    step_idx    INTEGER NOT NULL CHECK (step_idx BETWEEN 0 AND 8),
    phase       TEXT NOT NULL CHECK (phase IN ('council', 'review', 'audit')),
    round       INTEGER NOT NULL CHECK (round >= 1),
    attempt_id  INTEGER REFERENCES attempts (id) ON DELETE SET NULL,
    finding     TEXT NOT NULL, -- the reviewer's id (F1, …)
    severity    TEXT NOT NULL CHECK (severity IN ('blocker', 'major', 'nit')),
    file        TEXT,
    line        INTEGER,
    contract    TEXT,
    claim       TEXT NOT NULL,
    evidence    TEXT NOT NULL,
    fix         TEXT NOT NULL,
    status      TEXT NOT NULL CHECK (status IN ('open', 'fixed', 'disputed', 'dismissed', 'nit')),
    note        TEXT, -- a rebuttal's evidence
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    CHECK ((phase = 'review') = (step_idx > 0))
) STRICT;
INSERT INTO findings_new (id, task_id, step_idx, phase, round, attempt_id, finding, severity,
                          file, line, contract, claim, evidence, fix, status, note,
                          created_at, updated_at)
SELECT id, task_id, step_idx, CASE WHEN step_idx = 0 THEN 'council' ELSE 'review' END, round,
       attempt_id, finding, severity, file, line, contract, claim, evidence, fix, status, note,
       created_at, updated_at
FROM findings;
DROP TABLE findings;
ALTER TABLE findings_new RENAME TO findings;
CREATE INDEX findings_step ON findings (task_id, step_idx, round);

-- NULL until audited; `clean` (nothing to fix, or the review was skipped) or `fixing`
-- (the fix step was appended).
ALTER TABLE tasks ADD COLUMN audit TEXT CHECK (audit IN ('clean', 'fixing'));
