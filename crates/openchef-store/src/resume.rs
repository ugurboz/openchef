//! Approving a deferred request (R7.2, D-052): the approval queues a deferred turn on a
//! task that has stopped, and the task runs again until that turn's work is committed
//! or the user cancels it. The two moves this needs outside the task state machine,
//! out of a final status and back to it, happen only here.

use openchef_core::{Approval, ApprovalStatus, DecidedBy, StateMachine as _, TaskId, TaskStatus};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::approvals::{APPROVAL_COLUMNS, scan_approval};
use crate::sql::{cas_failed, exec_one, format_time, parse_enum};
use crate::tasks::{read_task, require_finished, stop_work};
use crate::{Error, Store};

/// A deferred request the user approved, and the turn it queued on its task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    /// The approved request (`allowed`, decided by the user).
    pub approval: Approval,
    /// The attempt that asked, when it was known.
    pub attempt: Option<i64>,
    /// The request as it was recorded (the `approvals.request` column): what the user
    /// saw and approved, input included (#130).
    pub request: Option<String>,
    /// The task's status before the turn, which it returns to.
    pub from: TaskStatus,
    /// The task's reason before the turn, restored with `from`.
    pub reason: Option<String>,
}

/// How a deferred turn ends for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeEnd {
    /// Its work is verified and committed.
    Finished,
    /// The user cancelled it.
    Cancelled,
}

impl ResumeEnd {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The task statuses a deferred request can be approved in: the task has stopped.
const STOPPED: [TaskStatus; 3] = [
    TaskStatus::Done,
    TaskStatus::NeedsAttention,
    TaskStatus::Failed,
];

fn read_approval(tx: &Connection, id: i64) -> Result<Approval, Error> {
    tx.query_row(
        &format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE id = ?1"),
        [id],
        |r| Ok(scan_approval(r)),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound(format!("approval {id}")))?
}

/// Whether a deferred turn is queued on `task`. Its implementer works on a step that
/// has ended already (verified, or failed before the task stopped), so the attempt
/// rules for a running step do not apply to it.
pub(crate) fn finishing_deferred(tx: &Connection, task: &str) -> Result<bool, Error> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE task_id = ?1 AND resume = 'queued')",
        [task],
        |r| r.get(0),
    )?)
}

/// The queued deferred turn of `task`, if any.
fn queued(tx: &Connection, task: &str) -> Result<Option<Resume>, Error> {
    type Row = (i64, Option<i64>, Option<String>, String, Option<String>);
    let row: Option<Row> = tx
        .query_row(
            "SELECT id, attempt_id, request, resume_from, resume_reason FROM approvals \
             WHERE task_id = ?1 AND resume = 'queued'",
            [task],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((id, attempt, request, from, reason)) = row else {
        return Ok(None);
    };
    Ok(Some(Resume {
        approval: read_approval(tx, id)?,
        attempt,
        request,
        from: parse_enum("approvals.resume_from", &from)?,
        reason,
    }))
}

impl Store {
    /// Approves a deferred request for the user and queues its turn: the request is
    /// `allowed` by the user, and its task, which must have stopped (done, needing
    /// attention or failed), runs again. The task's status and reason are kept on the
    /// request, for the task to return to.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`]; [`Error::Conflict`] on the approval when it is not deferred,
    /// on the task when it has not stopped or another deferred turn is queued on it;
    /// [`Error::Invalid`] on a task without steps.
    pub async fn approve_deferred(&self, id: i64) -> Result<Resume, Error> {
        let at = self.now();
        let now = format_time(at);
        self.write(move |tx| {
            let mut a = read_approval(tx, id)?;
            if a.status != ApprovalStatus::Deferred {
                return Err(Error::Conflict {
                    entity: "approval",
                    key: id.to_string(),
                    want: ApprovalStatus::Deferred.to_string(),
                    got: a.status.to_string(),
                });
            }
            // Only a task's request is ever deferred (D-044).
            let Some(tid) = a.task_id.clone() else {
                return Err(Error::Invalid(format!("approval {id} has no task")));
            };
            let task = read_task(tx, &tid)?;
            // The turn finishes the request within a step (R7.2). A plan that failed has
            // none, and its queued turn would stop every retry from planning again.
            let steps: i64 = tx.query_row(
                "SELECT COUNT(*) FROM steps WHERE task_id = ?1",
                [tid.as_str()],
                |r| r.get(0),
            )?;
            if steps == 0 {
                return Err(Error::Invalid(format!(
                    "task {tid} stopped before it had a plan; retry it first (openchef retry {tid})"
                )));
            }
            if let Some(other) = queued(tx, tid.as_str())? {
                return Err(Error::Conflict {
                    entity: "task",
                    key: tid.to_string(),
                    want: "stopped".to_owned(),
                    got: format!("{} (finishing request {})", task.status, other.approval.id),
                });
            }
            if !STOPPED.contains(&task.status) {
                return Err(Error::Conflict {
                    entity: "task",
                    key: tid.to_string(),
                    want: "stopped".to_owned(),
                    got: task.status.to_string(),
                });
            }
            let answer = match a.answer.as_deref() {
                Some(deferred) if !deferred.is_empty() => {
                    format!("{deferred}\nApproved by the user.")
                }
                Some(_) | None => "Approved by the user.".to_owned(),
            };
            let _updated = tx.execute(
                "UPDATE approvals SET status = 'allowed', answer = ?1, decided_by = 'user', decided_at = ?2, \
                 resume = 'queued', resume_from = ?3, resume_reason = ?4 WHERE id = ?5 AND status = 'deferred'",
                params![answer, now, task.status.as_str(), task.reason.as_deref(), id],
            )?;
            // The one way out of a final status (D-052): the deferred turn runs.
            if !exec_one(
                tx,
                "UPDATE tasks SET status = 'running', reason = NULL, resume_at = NULL, updated_at = ?1 \
                 WHERE id = ?2 AND status = ?3",
                params![now, tid.as_str(), task.status.as_str()],
            )? {
                return Err(cas_failed(
                    tx,
                    "task",
                    tid.as_str(),
                    task.status.as_str(),
                    "SELECT status FROM tasks WHERE id = ?1",
                    [tid.as_str()],
                ));
            }
            let (attempt, request): (Option<i64>, Option<String>) = tx.query_row(
                "SELECT attempt_id, request FROM approvals WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            a.status = ApprovalStatus::Allowed;
            a.answer = Some(answer);
            a.decided_by = Some(DecidedBy::User);
            a.decided_at = Some(at);
            a.resumed = true;
            Ok(Resume {
                approval: a,
                attempt,
                request,
                from: task.status,
                reason: task.reason,
            })
        })
        .await
    }

    /// The deferred turn queued on `task`, if any.
    ///
    /// # Errors
    ///
    /// When the store fails.
    pub async fn queued_resume(&self, task: &TaskId) -> Result<Option<Resume>, Error> {
        let task = task.clone();
        self.read(move |c| queued(c, task.as_str())).await
    }

    /// Ends `task`'s deferred turn: the task, now in `current`, returns to the status
    /// and reason it had before, and its work stops as on any move out of the active
    /// states. Returning to done still needs every step verified.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] when no deferred turn is queued; [`Error::Conflict`] when the
    /// task is not in `current`; [`Error::Invalid`] when done is not reachable.
    pub async fn end_resume(
        &self,
        task: &TaskId,
        current: TaskStatus,
        end: ResumeEnd,
    ) -> Result<openchef_core::Task, Error> {
        let (task, now) = (task.clone(), format_time(self.now()));
        self.write(move |tx| {
            let r = queued(tx, task.as_str())?
                .ok_or_else(|| Error::NotFound(format!("deferred turn of task {task}")))?;
            if current.is_terminal() {
                return Err(Error::Invalid(format!(
                    "task {task} is {current}; a deferred turn ends from a status that is not final"
                )));
            }
            // What the turn added may be what a done task lacked (D-137).
            let filled = r.from == TaskStatus::Done && end == ResumeEnd::Finished;
            let reason = r.reason.as_deref().filter(|_| !filled);
            // The other way out of the state machine (D-052): back where it was.
            if !exec_one(
                tx,
                "UPDATE tasks SET status = ?1, reason = ?2, resume_at = NULL, updated_at = ?3 \
                 WHERE id = ?4 AND status = ?5",
                params![
                    r.from.as_str(),
                    reason,
                    now,
                    task.as_str(),
                    current.as_str()
                ],
            )? {
                return Err(cas_failed(
                    tx,
                    "task",
                    task.as_str(),
                    current.as_str(),
                    "SELECT status FROM tasks WHERE id = ?1",
                    [task.as_str()],
                ));
            }
            stop_work(tx, &task, r.from, &now)?;
            if r.from == TaskStatus::Done {
                require_finished(tx, &task)?;
            }
            let _updated = tx.execute(
                "UPDATE approvals SET resume = ?1 WHERE id = ?2 AND resume = 'queued'",
                params![end.as_str(), r.approval.id],
            )?;
            read_task(tx, &task)
        })
        .await
    }
}
