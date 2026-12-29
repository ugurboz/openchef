//! The integration audit of a pipeline (§7.5 phase 5, D-042): after the last step the
//! task's verification runs on the integrated work, then a reviewer from a provider that
//! implemented no step reads the whole diff; when none can, a new session of one that did
//! (D-151). Blockers and majors become one appended fix step (D-112); everything else goes
//! to the report.

use openchef_core::{
    Attempt, AttemptRole, AttemptStatus, Audit, Importance, Kind, Step, TaskStatus,
};
use openchef_store::{FindingRow, NewAttempt};

use crate::audit;
use crate::debate::Level;
use crate::engine::{Error, Run};
use crate::events::EventKind;
use crate::review::{self, Finding, Review};
use crate::reviewing::{finding_rows, skip_reason};
use crate::router::{Agent, Avoid, NoAgent};

/// What follows the last verified step.
pub(crate) enum AfterSteps {
    /// The task is done (no audit, a clean one, or the fix step was the audit's).
    Done,
    /// The audit appended a fix step; the task runs again.
    Fix,
    /// The user's own `--verify` failed with no audit to fix it: the task waits for
    /// the user (#287).
    Parked,
}

/// How the audit's review went.
enum Reviewed {
    /// The reviewer's findings, stored.
    Findings(Vec<Finding>),
    /// No review: why.
    Skipped(String),
}

impl Run<'_> {
    /// Decides what happens once every step is verified: done, or an audit that is
    /// clean (done) or appends its fix step (the task runs again).
    pub(crate) async fn after_steps(&mut self) -> Result<AfterSteps, Error> {
        if self.task.kind != Kind::Pipeline {
            return Ok(AfterSteps::Done);
        }
        if let Some(audit) = self.store().audit(&self.task.id).await? {
            if audit == Audit::Fixing {
                self.store().audit_fixed(&self.task.id).await?;
            }
            return Ok(AfterSteps::Done);
        }
        self.reread_request().await?;
        let mut level = Level::new(audit::importance(&self.task, &self.steps));
        if !self.depth(level).audit {
            return self.users_verification().await;
        }
        if self.task.status == TaskStatus::Running {
            self.set_status(TaskStatus::Reviewing, "integration audit", None)
                .await?;
        }
        let commands = with_users(audit::commands(&self.steps), self.task.verify.as_deref());
        let mut blockers = self.integrated_verification(&commands).await?;
        let reviewed = self.audit_review(&commands, &mut level).await?;
        let summary = match &reviewed {
            Reviewed::Findings(found) => {
                let (blocking, other): (Vec<&Finding>, Vec<&Finding>) =
                    found.iter().partition(|f| f.severity.blocking());
                blockers.extend(blocking.into_iter().cloned());
                format!("{} reported for the report", other.len())
            }
            Reviewed::Skipped(why) => format!("review skipped: {why}"),
        };
        if blockers.is_empty() {
            self.store().audit_clean(&self.task.id).await?;
            let status = if matches!(reviewed, Reviewed::Skipped(_)) {
                "skipped"
            } else {
                "clean"
            };
            self.audit_finished(status, &summary);
            return Ok(AfterSteps::Done);
        }
        let index = u32::try_from(self.steps.len()).unwrap_or(u32::MAX) + 1;
        let step = audit::fix_step(
            &self.task,
            index,
            &blockers,
            &commands,
            audit::importance(&self.task, &self.steps),
            self.e.now(),
        );
        let step = self.store().append_audit_step(&self.task.id, step).await?;
        let ids: Vec<&str> = blockers.iter().map(|f| f.id.as_str()).collect();
        self.audit_finished(
            "fixing",
            &format!(
                "{} finding(s) ({}) go to step {}; {summary}",
                blockers.len(),
                ids.join(", "),
                step.index
            ),
        );
        self.steps.push(step);
        self.debate_steps = self.steps.len();
        self.set_status(TaskStatus::Running, "fixing the audit's findings", None)
            .await?;
        Ok(AfterSteps::Fix)
    }

    /// A pipeline without an audit still runs the user's own `--verify` on the
    /// integrated work (#287); a failure parks the task for the user.
    async fn users_verification(&mut self) -> Result<AfterSteps, Error> {
        let Some(command) = self.task.verify.clone() else {
            return Ok(AfterSteps::Done);
        };
        let dir = self.worktree()?.path.clone();
        let probe = Step {
            index: 0,
            verify: Some(command.clone()),
            ..self.steps[0].clone()
        };
        match self.verify_in(&self.task, &probe, &dir).await? {
            Some(o) if !o.passed => {
                let reason = format!(
                    "the task's verification `{command}` fails on the finished work; its output \
                     is in `openchef logs {}`",
                    self.task.id
                );
                self.park(TaskStatus::NeedsAttention, &reason, None).await?;
                Ok(AfterSteps::Parked)
            }
            Some(_) | None => Ok(AfterSteps::Done),
        }
    }

    /// Whether nobody but the audit reads step `i`: a plain step of work whose audit is
    /// due for more important parts (D-161).
    pub(crate) fn left_to_the_audit(&self, i: usize) -> bool {
        let whole = audit::importance(&self.task, &self.steps);
        self.steps[i].importance <= Importance::Normal
            && whole >= Importance::High
            && self.depth(Level::new(whole)).audit
    }

    /// Whether step `i` is the audit's fix step: it gets no review of its own, it *is*
    /// the fix round (D-042).
    pub(crate) async fn is_audit_fix(&self, i: usize) -> Result<bool, Error> {
        Ok(i + 1 == self.steps.len()
            && self.store().audit(&self.task.id).await? == Some(Audit::Fixing))
    }

    /// Runs every distinct verification command on the integration worktree; each
    /// failure is a blocker, recorded with the audit's findings.
    async fn integrated_verification(&self, commands: &[String]) -> Result<Vec<Finding>, Error> {
        let dir = self.worktree()?.path.clone();
        let mut failed = Vec::new();
        for command in commands {
            let probe = Step {
                index: 0,
                verify: Some(command.clone()),
                ..self.steps[0].clone()
            };
            if let Some(o) = self.verify_in(&self.task, &probe, &dir).await?
                && !o.passed
            {
                failed.push(audit::verification_finding(failed.len() + 1, command, &o));
            }
        }
        if !failed.is_empty() && self.audit_rows().await?.is_empty() {
            self.store()
                .record_findings(self.audit_finding_rows(None, &failed))
                .await?;
        }
        Ok(failed)
    }

    /// The audit's stored findings (a restart reuses them instead of reviewing again).
    async fn audit_rows(&self) -> Result<Vec<FindingRow>, Error> {
        Ok(self
            .store()
            .findings(&self.task.id)
            .await?
            .into_iter()
            .filter(|r| r.phase == "audit")
            .collect())
    }

    fn audit_finding_rows(&self, attempt: Option<i64>, findings: &[Finding]) -> Vec<FindingRow> {
        finding_rows(&self.task.id, 0, 1, attempt.unwrap_or(0), findings, None)
            .into_iter()
            .map(|mut r| {
                "audit".clone_into(&mut r.phase);
                r.attempt_id = attempt;
                r
            })
            .collect()
    }

    /// The whole-task review by a provider that implemented no step, or by a new session.
    async fn audit_review(
        &mut self,
        commands: &[String],
        level: &mut Level,
    ) -> Result<Reviewed, Error> {
        self.end_left_audit().await?;
        if let Some(found) = self.reviewed_before().await? {
            return Ok(Reviewed::Findings(found));
        }
        let implementers = self.implementers().await?;
        // The providers whose auditor did not work out, and why the last one did not; the
        // next provider takes over.
        let mut failed: Vec<String> = Vec::new();
        let mut lost: Option<String> = None;
        loop {
            if !self.debate_left(0).await? {
                let why = self.budget_reason(0);
                self.audit_skipped(&why);
                return Ok(Reviewed::Skipped(why));
            }
            let auditor = match self.route_auditor(&implementers, &failed).await? {
                Ok(a) => a,
                Err(no) => {
                    let why = lost.unwrap_or_else(|| {
                        format!("no agent can audit the work: {}", skip_reason(&no))
                    });
                    self.audit_skipped(&why);
                    return Ok(Reviewed::Skipped(why));
                }
            };
            if self.lower_for(level, 0, &auditor.pool) && !self.depth(*level).audit {
                let why = format!("the lowered debate ({}) has no audit", level.importance());
                self.audit_skipped(&why);
                return Ok(Reviewed::Skipped(why));
            }
            if let Some(why) = &lost {
                self.notice(0, None, format!("{why}; {} audits instead", auditor.name));
            }
            if !implementers.allows(&auditor) {
                let own = format!(
                    "no other provider can audit: a new session of {} reads the work",
                    auditor.name
                );
                self.notice(0, None, own);
            }
            match self.ask_auditor(&auditor, commands).await? {
                Ok(findings) => return Ok(Reviewed::Findings(findings)),
                Err(why) => {
                    failed.push(auditor.runtime);
                    lost = Some(why);
                }
            }
        }
    }

    /// An auditor whose provider implemented no step. When none can work now, one whose
    /// provider did: a session that did not write the code still finds most of what it
    /// breaks, and otherwise nobody reads the change (D-151).
    async fn route_auditor(
        &self,
        implementers: &Avoid,
        failed: &[String],
    ) -> Result<Result<Agent, NoAgent>, Error> {
        let last = &self.steps[self.steps.len() - 1];
        let mut others = implementers.clone();
        others.runtimes.extend_from_slice(failed);
        let found = self.free_judge(0, last, &others).await?;
        Ok(found.or_else(|no| {
            let anyone = Avoid::runtimes(failed);
            let router = &self.e.cfg.router;
            let own = router.route_independent(&self.task, last, &anyone);
            own.map_err(|_| no)
        }))
    }

    /// Whether another agent read every planned step on its own.
    async fn steps_reviewed(&self) -> Result<bool, Error> {
        let attempts = self.store().attempts(&self.task.id).await?;
        Ok(self.steps.iter().all(|s| {
            attempts.iter().any(|a| {
                a.step_index == s.index
                    && a.role == AttemptRole::Review
                    && a.status == AttemptStatus::Succeeded
            })
        }))
    }

    /// `auditor`'s recorded attempt: its findings, or why there are none.
    async fn ask_auditor(
        &self,
        auditor: &Agent,
        commands: &[String],
    ) -> Result<Result<Vec<Finding>, String>, Error> {
        let a = self
            .store()
            .start_attempt(NewAttempt {
                task_id: self.task.id.clone(),
                step_index: 0,
                role: AttemptRole::Audit,
                agent: auditor.name.clone(),
                runtime: auditor.runtime.clone(),
                model: auditor.model.clone().unwrap_or_default(),
                pool: auditor.pool.clone(),
            })
            .await?;
        let mut ev = self.event(EventKind::AuditStarted);
        ev.attempt = Some(a.id);
        ev.agent = Some(auditor.name.clone());
        self.publish(ev);
        match self.audit_turns(&a, auditor, commands).await? {
            Ok(r) => {
                // First what was found: a daemon stopped in between must not take the
                // audit for one that found nothing.
                self.store()
                    .record_findings(self.audit_finding_rows(Some(a.id), &r.findings))
                    .await?;
                self.store()
                    .end_attempt(a.id, AttemptStatus::Succeeded, "audited")
                    .await?;
                Ok(Ok(r.findings))
            }
            Err(why) => {
                self.store()
                    .end_attempt(a.id, AttemptStatus::Failed, &why)
                    .await?;
                Ok(Err(why))
            }
        }
    }

    /// The auditor's session: its review turn and one repair turn.
    async fn audit_turns(
        &self,
        a: &Attempt,
        auditor: &Agent,
        commands: &[String],
    ) -> Result<Result<Review, String>, Error> {
        let diff = self
            .worktree()?
            .diff_from(self.base_commit(), review::MAX_DIFF + 1)
            .await?;
        let prompt = audit::prompt(
            &self.task,
            &self.steps,
            commands,
            self.steps_reviewed().await?,
            &review::bounded_diff(&diff),
        );
        let mut live = match self.open_session(a, auditor, None, None, 1).await {
            Ok(l) => Some(l),
            Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
            Err(e) => {
                return Ok(Err(format!(
                    "auditor {} could not start: {e}",
                    auditor.name
                )));
            }
        };
        let answered = self.review_turns(0, a, auditor, &prompt, &mut live).await;
        self.close_quietly(live, 0, a.id).await;
        answered
    }

    /// Every runtime whose implementer finished a step.
    async fn implementers(&self) -> Result<Avoid, Error> {
        let mut avoid = Avoid::default();
        for a in self.store().attempts(&self.task.id).await? {
            if a.role == AttemptRole::Implement
                && a.status == AttemptStatus::Succeeded
                && !avoid.runtimes.contains(&a.runtime)
            {
                avoid.runtimes.push(a.runtime);
            }
        }
        Ok(avoid)
    }

    /// Ends an audit attempt a stopped daemon left running; the audit runs again.
    async fn end_left_audit(&self) -> Result<(), Error> {
        for a in self.store().attempts(&self.task.id).await? {
            if a.role == AttemptRole::Audit && a.status == AttemptStatus::Running {
                drop(self.settle(&a).await?);
                // Its findings are stored at once, after its answer: it had finished.
                let found = self.audit_rows().await?;
                let (status, why) = if found.iter().any(|r| r.attempt_id == Some(a.id)) {
                    (AttemptStatus::Succeeded, "audited")
                } else {
                    (AttemptStatus::Interrupted, "daemon restart during audit")
                };
                self.store().end_attempt(a.id, status, why).await?;
            }
        }
        Ok(())
    }

    /// The findings of an audit review that finished before a restart.
    async fn reviewed_before(&self) -> Result<Option<Vec<Finding>>, Error> {
        let reviewed = self
            .store()
            .attempts(&self.task.id)
            .await?
            .iter()
            .any(|a| a.role == AttemptRole::Audit && a.status == AttemptStatus::Succeeded);
        if !reviewed {
            return Ok(None);
        }
        let found = self
            .audit_rows()
            .await?
            .iter()
            .filter(|r| r.attempt_id.is_some())
            .filter_map(crate::reviewing::stored_finding)
            .collect();
        Ok(Some(found))
    }

    fn audit_skipped(&self, why: &str) {
        self.notice(0, None, format!("integration audit review skipped: {why}"));
    }

    /// Publishes `audit_finished`.
    fn audit_finished(&self, status: &str, message: &str) {
        let mut ev = self.event(EventKind::AuditFinished);
        ev.status = Some(status.to_owned());
        ev.message = Some(message.to_owned());
        self.publish(ev);
    }
}

/// The plan's commands and the user's own `--verify` (#287), each once, the user's last.
fn with_users(mut commands: Vec<String>, users: Option<&str>) -> Vec<String> {
    if let Some(v) = users.map(str::trim).filter(|v| !v.is_empty())
        && !commands.iter().any(|c| c == v)
    {
        commands.push(v.to_owned());
    }
    commands
}
