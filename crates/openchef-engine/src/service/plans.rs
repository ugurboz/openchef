//! A pipeline's plan before it runs: approve, reject and edit, by the user or Chef.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Service {
    /// Approves a pipeline's plan: its steps run (§7.5 phase 3).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the task awaits approval.
    pub async fn approve(&self, id: &TaskId) -> Result<Task, Error> {
        self.inner
            .approve(id, "plan approved by the user", true)
            .await
    }

    /// Approves a pipeline's plan for Chef (D-061): with the user's recorded consent or
    /// `[chef] auto_start`. The user did not see the plan's commands in a plan box, so
    /// they keep the planner-command check (#309).
    ///
    /// # Errors
    ///
    /// As [`Service::approve`].
    pub async fn approve_by_chef(&self, id: &TaskId) -> Result<Task, Error> {
        self.inner.approve(id, "plan approved by Chef", false).await
    }

    /// Rejects a pipeline's plan, cancelling the task.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the task awaits approval.
    pub async fn reject(&self, id: &TaskId, reason: Option<&str>) -> Result<Task, Error> {
        let t = self.inner.awaiting(id).await?;
        let why = reason.map_or_else(
            || "plan rejected".to_owned(),
            |r| format!("plan rejected: {r}"),
        );
        let got = self
            .inner
            .store
            .transition_task(
                id,
                t.status,
                TaskStatus::Cancelled,
                TaskChange {
                    reason: Some(why.clone()),
                    ..TaskChange::default()
                },
            )
            .await?;
        let _was_auto = self.inner.state().auto_approve.remove(id);
        self.inner.status_event(id, TaskStatus::Cancelled, &why);
        self.inner.events.close_task(id);
        Ok(got)
    }

    /// Replaces a pipeline's plan before approval (`openchef plan edit`), under the same
    /// validation as the planner's.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an invalid plan or a task that does not await approval.
    pub async fn edit_plan(&self, id: &TaskId, p: &Plan) -> Result<Vec<Step>, Error> {
        self.replan(id, p, "the user").await
    }

    /// [`Service::edit_plan`] for Chef: the event names Chef, so Chef and the user can
    /// tell their edits apart (#312).
    ///
    /// # Errors
    ///
    /// As [`Service::edit_plan`].
    pub async fn edit_plan_by_chef(&self, id: &TaskId, p: &Plan) -> Result<Vec<Step>, Error> {
        self.replan(id, p, "Chef").await
    }

    /// Chef replaces the task's own verification command while its plan waits (#460),
    /// so a user's note like "pytest is not installed" reaches the final check too;
    /// `None` drops it.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the task's plan does not wait for approval.
    pub async fn set_verify_by_chef(
        &self,
        id: &TaskId,
        verify: Option<String>,
    ) -> Result<(), Error> {
        let _t = self.inner.awaiting(id).await?;
        let _changed = self.inner.store.set_verify(id, verify).await?;
        Ok(())
    }

    /// The branch a done task's work is in, when it was merged by anyone (#312), so
    /// Chef does not offer a merge the user made. `None` for a folder task, a task that
    /// is not done, or a branch not merged yet.
    pub async fn merged_into(&self, t: &Task) -> Option<String> {
        if t.status != TaskStatus::Done {
            return None;
        }
        let (into, with) = self.inner.landed(t).await?;
        Some(match with {
            Some(by) => format!("{into} (task {by} brought it in)"),
            None => into,
        })
    }

    /// The project's commit and merge hooks, which the task's commits did not run
    /// (#575). Empty for a folder task.
    pub async fn commit_hooks(&self, t: &Task) -> Vec<String> {
        commit_hooks(t).await
    }

    async fn replan(&self, id: &TaskId, p: &Plan, by: &str) -> Result<Vec<Step>, Error> {
        let _t = self.inner.awaiting(id).await?;
        let problems = crate::plan::problems(p);
        if !problems.is_empty() {
            return Err(Error::Invalid(format!(
                "the plan is not valid: {}",
                problems.join("; ")
            )));
        }
        let steps = self
            .inner
            .store
            .set_plan(id, p.steps(id, self.inner.now()))
            .await
            .map_err(|e| {
                if e.is_invalid() {
                    Error::Invalid(e.to_string())
                } else {
                    Error::Store(e)
                }
            })?;
        let mut ev = Event::new(id, self.inner.now(), EventKind::Notice);
        ev.message = Some(format!("plan edited by {by}: {} steps", steps.len()));
        self.inner.sink.publish(ev);
        Ok(steps)
    }
}
