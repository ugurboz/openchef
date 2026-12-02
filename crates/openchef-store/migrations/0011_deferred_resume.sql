-- Approving a deferred request (R7.2, D-052) queues a deferred turn on its task: the
-- agent that asked completes the deferred part, the step is verified again and the
-- work is committed. `resume` follows that turn: `queued` until its work is committed
-- (`finished`) or the user cancels it (`cancelled`). `resume_from` and `resume_reason`
-- are the task's status and reason before the turn, which it returns to.
ALTER TABLE approvals ADD COLUMN resume TEXT CHECK (resume IN ('queued', 'finished', 'cancelled'));
ALTER TABLE approvals ADD COLUMN resume_from TEXT CHECK (resume_from IN ('done', 'needs_attention', 'failed'));
ALTER TABLE approvals ADD COLUMN resume_reason TEXT;

-- One deferred turn per task at a time.
CREATE UNIQUE INDEX approvals_resume ON approvals (task_id) WHERE resume = 'queued';
