//! The integration audit's record on a task (§7.5 phase 5, D-042): whether it ran, and
//! the fix step it may append.

use openchef_core::{Audit, MAX_STEPS_WITH_AUDIT, Step, StepStatus, TaskId, TaskStatus};
use rusqlite::{OptionalExtension as _, params};

use crate::sql::{exec_one, format_time, parse_enum};
use crate::tasks::insert_step;
use crate::{Error, Store};

impl Store {
    /// How the task's audit ended; `None` before it ran.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`] for an unknown task.
    pub async fn audit(&self, id: &TaskId) -> Result<Option<Audit>, Error> {
        let id = id.clone();
        self.read(move |c| {
            let row: Option<Option<String>> = c
                .query_row(
                    "SELECT audit FROM tasks WHERE id = ?1",
                    [id.as_str()],
                    |r| r.get(0),
                )
                .optional()?;
            let audit = row.ok_or_else(|| Error::NotFound(format!("task {id}")))?;
            audit.map(|a| parse_enum("tasks.audit", &a)).transpose()
        })
        .await
    }

    /// Records a clean audit of a reviewing task.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] unless the task is reviewing and not audited yet.
    pub async fn audit_clean(&self, id: &TaskId) -> Result<(), Error> {
        let id = id.clone();
        self.write(move |tx| {
            if exec_one(
                tx,
                "UPDATE tasks SET audit = 'clean' WHERE id = ?1 AND status = ?2 AND audit IS NULL",
                params![id.as_str(), TaskStatus::Reviewing.as_str()],
            )? {
                Ok(())
            } else {
                Err(not_auditable(tx, &id))
            }
        })
        .await
    }

    /// The audit's fix step is verified: the findings it was given are fixed.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn audit_fixed(&self, id: &TaskId) -> Result<(), Error> {
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            let _changed = tx.execute(
                "UPDATE findings SET status = 'fixed', updated_at = ?1 \
                 WHERE task_id = ?2 AND phase = 'audit' AND status = 'open'",
                params![now, id.as_str()],
            )?;
            Ok(())
        })
        .await
    }

    /// Appends the audit's fix step to a reviewing task and records the audit as
    /// `fixing`, together: the step must be fresh, numbered right after the last step
    /// and within [`MAX_STEPS_WITH_AUDIT`].
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad step; [`Error::Conflict`] unless the task is
    /// reviewing and not audited yet.
    pub async fn append_audit_step(&self, id: &TaskId, mut step: Step) -> Result<Step, Error> {
        if step.status != StepStatus::Pending
            || step.retries != 0
            || step.verified_commit.is_some()
            || step.title.trim().is_empty()
            || step.prompt.trim().is_empty()
        {
            return Err(Error::Invalid(format!(
                "audit step of {id}: not a fresh pending step with a title and prompt"
            )));
        }
        let now = self.now();
        step.task_id = id.clone();
        step.updated_at = now;
        let id = id.clone();
        self.write(move |tx| {
            let last: u32 = tx.query_row(
                "SELECT COALESCE(MAX(idx), 0) FROM steps WHERE task_id = ?1",
                [id.as_str()],
                |r| r.get(0),
            )?;
            let want = last + 1;
            if step.index != want
                || usize::try_from(want).unwrap_or(usize::MAX) > MAX_STEPS_WITH_AUDIT
            {
                return Err(Error::Invalid(format!(
                    "audit step of {id}: index {} (want {want}, at most {MAX_STEPS_WITH_AUDIT})",
                    step.index
                )));
            }
            if !exec_one(
                tx,
                "UPDATE tasks SET audit = 'fixing' WHERE id = ?1 AND status = ?2 AND audit IS NULL",
                params![id.as_str(), TaskStatus::Reviewing.as_str()],
            )? {
                return Err(not_auditable(tx, &id));
            }
            insert_step(tx, &id, &step, &format_time(now))?;
            Ok(step)
        })
        .await
    }
}

/// Why an audit could not be recorded: the task is missing, not reviewing, or audited.
fn not_auditable(tx: &rusqlite::Transaction<'_>, id: &TaskId) -> Error {
    let row: Result<Option<(String, Option<String>)>, _> = tx
        .query_row(
            "SELECT status, audit FROM tasks WHERE id = ?1",
            [id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional();
    match row {
        Ok(Some((status, audit))) => Error::Conflict {
            entity: "task",
            key: id.to_string(),
            want: "reviewing, not audited".to_owned(),
            got: format!("{status}, audit {}", audit.as_deref().unwrap_or("none")),
        },
        Ok(None) => Error::NotFound(format!("task {id}")),
        Err(e) => e.into(),
    }
}
