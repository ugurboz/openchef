//! A deferred turn (R7.2, D-052): the user approved a request an unattended task
//! deferred, so the agent that asked completes that part. Its session resumes (D-012)
//! with the approved request allowed exactly; the step's verification runs again; the
//! work is committed with the request's trailer and the task returns to the status it
//! had. A failed verification or agent parks the task in `needs_attention` with the
//! turn still queued, so `openchef retry` runs it again; quota and failover work as on
//! any step.

use openchef_core::{Attempt, AttemptRole, AttemptStatus, TurnKind};
use openchef_gitws::StepCommit;
use openchef_runtime::{Failure, FailureKind, SessionRef};
use openchef_store::{NewAttempt, Resume, ResumeEnd};
use time::OffsetDateTime;

use crate::engine::{Error, Run};
use crate::events::EventKind;
use crate::prompts::{chef_prompt, confined_note, deferred_fresh_prompt, deferred_prompt};
use crate::router::Agent;
use crate::session::Live;
use crate::steer::Order;
use crate::step::patch_path;
use crate::turn::TurnEnd;

/// How one agent's deferred turn ended.
enum DeferredEnd {
    /// Committed, or the task was parked: the run is over.
    Over,
    /// The agent's pool ran out of quota: route to another one.
    Failover {
        pool: String,
        resets_at: Option<OffsetDateTime>,
    },
}

/// The patches of a stopped step's unfinished work, by the request finished meanwhile.
const ASIDE: &str = "before-deferred-";

/// A session a deferred turn continues: the native reference and its store row.
type Source = (SessionRef, i64);

impl Run<'_> {
    /// Runs the deferred turn of `r` until its work is committed or the task is parked.
    pub(crate) async fn deferred(&mut self, r: Resume) -> Result<(), Error> {
        if self.steps.is_empty() {
            return Err(Error::Config(format!(
                "task {} has no step to finish request {} in",
                self.task.id, r.approval.id
            )));
        }
        self.workspace().await?;
        let attempts = self.store().attempts(&self.task.id).await?;
        // A deferred turn a previous daemon left running ends here; its conversation
        // continues below.
        for a in attempts
            .iter()
            .filter(|a| a.status == AttemptStatus::Running)
        {
            drop(self.settle(a).await?);
            self.store()
                .end_attempt(
                    a.id,
                    AttemptStatus::Interrupted,
                    "daemon restart during a deferred turn",
                )
                .await?;
        }
        // A previous daemon committed the turn's work and stopped before the task went
        // back: finish there, without running the agent again.
        if let Some(sha) = self
            .worktree()?
            .find_deferred_commit(self.base_commit(), r.approval.id)
            .await?
        {
            return self.deferred_done(&r, None, &sha).await;
        }
        let asked = r
            .attempt
            .and_then(|id| attempts.iter().find(|a| a.id == id));
        let i = asked
            .and_then(|a| self.steps.iter().position(|s| s.index == a.step_index))
            .unwrap_or(self.steps.len() - 1);
        let named = asked
            .map(|a| self.agent_of(a))
            .or_else(|| self.e.cfg.router.agent_named(&r.approval.agent));
        let mut agent = match named {
            Some(a) => a,
            None => match self.e.cfg.router.route(&self.task, &self.steps[i], &[]) {
                Ok(a) => a,
                Err(no) => return self.no_agent(no, None).await,
            },
        };
        let mut source = match asked {
            Some(a) => self.resumable(&agent, a, &attempts).await?,
            None => None,
        };
        self.set_aside(r.approval.id, i).await?;
        self.grant = Some(r.clone());
        let (mut exclude, mut earliest): (Vec<String>, Option<OffsetDateTime>) = (Vec::new(), None);
        loop {
            match self.deferred_attempt(&r, i, &agent, source.take()).await? {
                DeferredEnd::Over => return Ok(()),
                DeferredEnd::Failover { pool, resets_at } => {
                    exclude.push(pool);
                    if let Some(at) = resets_at {
                        earliest = Some(earliest.map_or(at, |e| e.min(at)));
                    }
                    agent = match self
                        .e
                        .cfg
                        .router
                        .route(&self.task, &self.steps[i], &exclude)
                    {
                        Ok(a) => a,
                        Err(no) => return self.no_agent(no, earliest).await,
                    };
                }
            }
        }
    }

    /// The configured agent of an attempt, or one rebuilt from its record; with the
    /// model the attempt ran on, which the task or Chef may have named.
    pub(crate) fn agent_of(&self, a: &Attempt) -> Agent {
        let ran = (!a.model.is_empty()).then(|| a.model.clone());
        match self.e.cfg.router.agent_named(&a.agent) {
            Some(named) if named.runtime == a.runtime => Agent {
                model: ran.or(named.model),
                ..named
            },
            Some(named) => named,
            None => Agent {
                name: a.agent.clone(),
                runtime: a.runtime.clone(),
                model: ran,
                pool: a.pool.clone(),
                effort: None,
            },
        }
    }

    /// The newest conversation of `agent` on the asking attempt's step, from the
    /// asking attempt on: the session that asked, or an earlier deferred turn's. Only
    /// an implementer's conversation continues; a reviewer's request gets a fresh one.
    async fn resumable(
        &self,
        agent: &Agent,
        asked: &Attempt,
        attempts: &[Attempt],
    ) -> Result<Option<Source>, Error> {
        let candidates = attempts.iter().rev().filter(|a| {
            a.id >= asked.id
                && a.step_index == asked.step_index
                && a.agent == agent.name
                && a.runtime == agent.runtime
                && a.role == AttemptRole::Implement
        });
        for a in candidates {
            let sessions = self.store().sessions(a.id).await?;
            if let Some((s, native)) = sessions
                .into_iter()
                .rev()
                .find_map(|s| s.native_id.clone().map(|n| (s, n)))
            {
                let reference = SessionRef {
                    runtime: s.runtime.clone(),
                    id: native,
                };
                return Ok(Some((reference, s.id)));
            }
        }
        Ok(None)
    }

    /// One agent's deferred turn: an attempt on the step, the session (resumed when
    /// possible, else fresh), the turn, verification and the commit.
    async fn deferred_attempt(
        &mut self,
        r: &Resume,
        i: usize,
        agent: &Agent,
        source: Option<Source>,
    ) -> Result<DeferredEnd, Error> {
        let index = self.steps[i].index;
        let a = self
            .store()
            .start_attempt(NewAttempt {
                task_id: self.task.id.clone(),
                step_index: index,
                role: AttemptRole::Implement,
                agent: agent.name.clone(),
                runtime: agent.runtime.clone(),
                model: agent.model.clone().unwrap_or_default(),
                pool: agent.pool.clone(),
            })
            .await?;
        let mut ev = self.event(EventKind::AttemptStarted);
        ev.step = Some(index);
        ev.attempt = Some(a.id);
        ev.agent = Some(agent.name.clone());
        self.publish(ev);
        let (live, resumed, seq) = match self.deferred_session(&a, agent, source).await {
            Ok(opened) => opened,
            Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
            Err(e) => {
                let reason = format!("agent {} could not start: {e}", agent.name);
                return self.deferred_failed(r, &a, None, &reason).await;
            }
        };
        let mut ev = self.event(EventKind::DeferredResumed);
        ev.step = Some(index);
        ev.attempt = Some(a.id);
        ev.agent = Some(agent.name.clone());
        ev.status = Some(if resumed { "resumed" } else { "fresh" }.to_owned());
        ev.approval = Some(r.approval.clone());
        self.publish(ev);
        let msg = if resumed {
            deferred_prompt(&r.approval.summary)
        } else {
            deferred_fresh_prompt(
                &self.task,
                &self.steps[i],
                self.total(),
                &r.approval.summary,
            )
        };
        let mut live = Some(live);
        let result = self
            .deferred_turns(r, i, &a, agent, msg, seq, &mut live)
            .await;
        self.close_quietly(live, index, a.id).await;
        result
    }

    /// Opens the deferred turn's session: `source` resumed, or a fresh one when there
    /// is none or it cannot resume. Returns the session, whether it resumed, and its
    /// sequence number in the attempt.
    async fn deferred_session(
        &self,
        a: &Attempt,
        agent: &Agent,
        source: Option<Source>,
    ) -> Result<(Live, bool, u32), Error> {
        if let Some((reference, from)) = source {
            match self
                .open_session(a, agent, Some(reference), Some(from), 1)
                .await
            {
                Ok(live) => return Ok((live, true, 1)),
                Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                Err(e) => self.notice(
                    a.step_index,
                    Some(a.id),
                    format!("the session that asked could not resume ({e}); starting a fresh one"),
                ),
            }
            return Ok((self.open_session(a, agent, None, None, 2).await?, false, 2));
        }
        Ok((self.open_session(a, agent, None, None, 1).await?, false, 1))
    }

    /// The session moves into the sandbox (D-085): the next message, or why it could
    /// not resume there.
    async fn deferred_confine(
        &mut self,
        attempt: &Attempt,
        agent: &Agent,
        live: &mut Option<Live>,
        seq: u32,
        i: usize,
        reason: &str,
    ) -> Result<Result<String, String>, Error> {
        match self.confine(attempt, agent, live, seq, reason).await {
            Ok(()) => Ok(Ok(chef_prompt(
                &self.task,
                &self.steps[i],
                self.total(),
                &confined_note(reason),
            ))),
            Err(e) if e.stopped() || self.shutdown.is_cancelled() => Err(e),
            Err(e) => Ok(Err(format!(
                "agent {} could not resume in the sandbox: {e}",
                agent.name
            ))),
        }
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "the turn loop of one deferred attempt, as attempt_turns"
    )]
    async fn deferred_turns(
        &mut self,
        resume: &Resume,
        i: usize,
        attempt: &Attempt,
        agent: &Agent,
        msg: String,
        mut seq: u32,
        live: &mut Option<Live>,
    ) -> Result<DeferredEnd, Error> {
        let lim = self.e.cfg.limits;
        let index = self.steps[i].index;
        let (mut kind, mut msg) = (TurnKind::Prompt, msg);
        let (mut rate_limits, mut resumed) = (0_u32, false);
        loop {
            let Some(session) = live.as_mut() else {
                return Err(Error::Session("the attempt has no session".into()));
            };
            let failure = match self
                .run_turn(session, attempt, agent, kind, &msg, None)
                .await?
            {
                TurnEnd::Completed(_) => {
                    return self
                        .deferred_verified(resume, i, attempt, agent, live)
                        .await;
                }
                TurnEnd::Loop => {
                    format!("the same tool call was repeated {} times", lim.loop_repeats)
                }
                TurnEnd::Stall(why) => why,
                TurnEnd::Steered(Order::Message(text)) => {
                    self.reread_request().await?;
                    (kind, msg) = (
                        TurnKind::Nudge,
                        chef_prompt(&self.task, &self.steps[i], self.total(), &text),
                    );
                    continue;
                }
                TurnEnd::Steered(Order::Confine(reason)) => {
                    seq += 1;
                    match self
                        .deferred_confine(attempt, agent, live, seq, i, &reason)
                        .await?
                    {
                        Ok(next) => {
                            (kind, msg) = (TurnKind::Nudge, next);
                            continue;
                        }
                        Err(why) => why,
                    }
                }
                TurnEnd::Steered(Order::Restart(reason) | Order::Reassign { reason, .. }) => {
                    format!("Chef stopped it: {reason}")
                }
                TurnEnd::Failed(f) => match f.kind {
                    FailureKind::RateLimited if rate_limits < lim.rate_limit_retries => {
                        rate_limits += 1;
                        self.backoff(index, attempt, &f, rate_limits).await?;
                        continue;
                    }
                    FailureKind::RateLimited | FailureKind::QuotaExhausted => {
                        return self
                            .deferred_exhausted(attempt, live.take(), agent, &f)
                            .await;
                    }
                    FailureKind::Crashed
                    | FailureKind::Protocol
                    | FailureKind::Interrupted
                    | FailureKind::Timeout
                        if !resumed =>
                    {
                        resumed = true;
                        seq += 1;
                        let Some(old) = live.take() else {
                            return Err(Error::Session("the attempt has no session".into()));
                        };
                        match self
                            .resume(
                                attempt,
                                agent,
                                old,
                                seq,
                                "resuming the session after a failure",
                            )
                            .await
                        {
                            Ok(reopened) => {
                                *live = Some(reopened);
                                (kind, msg) = (
                                    TurnKind::Recovery,
                                    deferred_prompt(&resume.approval.summary),
                                );
                                continue;
                            }
                            Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                            Err(e) => format!("agent {} could not resume: {e}", agent.name),
                        }
                    }
                    FailureKind::Crashed
                    | FailureKind::Protocol
                    | FailureKind::Interrupted
                    | FailureKind::Timeout
                    | FailureKind::Auth
                    | FailureKind::NotInPlan
                    | FailureKind::ContextOverflow
                    | FailureKind::Unknown => format!(
                        "agent {} failed ({}): {}",
                        agent.name,
                        f.kind.as_str(),
                        f.message
                    ),
                },
            };
            return self
                .deferred_failed(resume, attempt, live.take(), &failure)
                .await;
        }
    }

    /// The turn completed: verification again, then the commit and the task back
    /// where it was; a failure parks the task with the output.
    async fn deferred_verified(
        &mut self,
        r: &Resume,
        i: usize,
        a: &Attempt,
        agent: &Agent,
        live: &mut Option<Live>,
    ) -> Result<DeferredEnd, Error> {
        let index = self.steps[i].index;
        if let Some(o) = self.verify(i).await?
            && !o.passed
        {
            let reason = format!(
                "request {}: verification {} after the deferred turn\nOutput of {}:\n{}",
                r.approval.id,
                o.summary(),
                self.steps[i].verify.as_deref().unwrap_or(""),
                o.output.trim_end_matches('\n')
            );
            return self.deferred_failed(r, a, live.take(), &reason).await;
        }
        self.close_quietly(live.take(), index, a.id).await;
        self.ensure_active().await?;
        let commit = StepCommit {
            task: self.task.id.to_string(),
            step: index,
            agent: agent.name.clone(),
            pool: agent.pool.clone(),
            subject: format!(
                "{} (deferred request {})",
                self.steps[i].title, r.approval.id
            ),
        };
        let sha = self
            .worktree()?
            .commit_deferred(self.base_commit(), &commit, r.approval.id)
            .await?;
        self.store()
            .end_attempt(a.id, AttemptStatus::Succeeded, "deferred work committed")
            .await?;
        self.attempt_ended(
            index,
            a,
            agent,
            AttemptStatus::Succeeded,
            "deferred work committed",
        );
        self.deferred_done(r, Some(a), &sha).await?;
        Ok(DeferredEnd::Over)
    }

    /// Saves what a later step left unfinished in the worktree and takes it out, so the
    /// deferred turn of the finished step `i` does not commit it as its own work, which
    /// no reviewer would see. [`Run::put_back`] returns it. Not in the user's own folder,
    /// where nothing is reset (D-049).
    async fn set_aside(&self, approval: i64, i: usize) -> Result<(), Error> {
        let finished = |s: &openchef_core::Step| s.status == openchef_core::StepStatus::Verified;
        let wt = self.worktree()?;
        if wt.in_place() || !finished(&self.steps[i]) || self.steps.iter().all(finished) {
            return Ok(());
        }
        let (file, _) = patch_path(wt, &format!("{ASIDE}{approval}.patch"));
        // There already: this turn runs again, over its own partial work.
        if !file.exists() && wt.capture_patch(&file).await? {
            wt.reset_to(&wt.head().await?).await?;
        }
        Ok(())
    }

    /// Puts the unfinished work [`Run::set_aside`] took out back, after the deferred turn
    /// ended or was cancelled.
    pub(crate) async fn put_back(&self) -> Result<(), Error> {
        let Some(wt) = self.wt.as_ref() else {
            return Ok(());
        };
        let (dir, _) = patch_path(wt, "");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(());
        };
        for file in entries.flatten().map(|e| e.path()) {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.starts_with(ASIDE) {
                continue;
            }
            if wt.apply_patch(&file).await? {
                std::fs::remove_file(&file)
                    .map_err(|e| Error::Config(format!("remove {}: {e}", file.display())))?;
                continue;
            }
            let kept = file.with_file_name(name.replacen(ASIDE, "unfinished-", 1));
            std::fs::rename(&file, &kept)
                .map_err(|e| Error::Config(format!("rename {}: {e}", file.display())))?;
            self.notice(
                0,
                None,
                format!(
                    "the unfinished work of the step that stopped does not fit the deferred \
                     work; it is saved in {}",
                    kept.display()
                ),
            );
        }
        Ok(())
    }

    /// The turn's work is committed in `sha`: the task returns where it was.
    async fn deferred_done(
        &mut self,
        r: &Resume,
        a: Option<&Attempt>,
        sha: &str,
    ) -> Result<(), Error> {
        self.put_back().await?;
        self.deferred_finished(r, a, "committed", sha);
        self.task = self
            .store()
            .end_resume(&self.task.id, self.task.status, ResumeEnd::Finished)
            .await?;
        let mut ev = self.event(EventKind::TaskStatus);
        ev.status = Some(self.task.status.to_string());
        ev.message = Some(format!(
            "request {} done in {}",
            r.approval.id,
            crate::prompts::short(sha)
        ));
        self.publish(ev);
        Ok(())
    }

    /// The deferred turn failed: the attempt fails and the task needs attention, with
    /// the turn still queued for `openchef retry`.
    async fn deferred_failed(
        &mut self,
        r: &Resume,
        a: &Attempt,
        live: Option<Live>,
        reason: &str,
    ) -> Result<DeferredEnd, Error> {
        let index = a.step_index;
        self.close_quietly(live, index, a.id).await;
        self.store()
            .end_attempt(a.id, AttemptStatus::Failed, reason)
            .await?;
        let mut ev = self.event(EventKind::AttemptEnded);
        ev.step = Some(index);
        ev.attempt = Some(a.id);
        ev.agent = Some(a.agent.clone());
        ev.status = Some(AttemptStatus::Failed.to_string());
        ev.message = Some(reason.to_owned());
        self.publish(ev);
        self.e.board.clear(a.id);
        self.deferred_finished(r, Some(a), "failed", reason);
        self.park(
            openchef_core::TaskStatus::NeedsAttention,
            &format!("deferred {reason}"),
            None,
        )
        .await?;
        Ok(DeferredEnd::Over)
    }

    /// The pool ran out of quota: the attempt fails over and another agent continues in
    /// the same workspace with a fresh session (§7.2). The partial work stays in place
    /// for it: the step's own work is committed already.
    async fn deferred_exhausted(
        &mut self,
        a: &Attempt,
        live: Option<Live>,
        agent: &Agent,
        f: &Failure,
    ) -> Result<DeferredEnd, Error> {
        self.close_quietly(live, a.step_index, a.id).await;
        self.store()
            .end_attempt(a.id, AttemptStatus::FailedOver, f.kind.as_str())
            .await?;
        if let Some(cb) = &self.e.cfg.pool_exhausted {
            cb(&agent.pool, f.resets_at);
        }
        self.attempt_ended(
            a.step_index,
            a,
            agent,
            AttemptStatus::FailedOver,
            &f.message,
        );
        self.notice(
            a.step_index,
            None,
            format!(
                "{} ran out of quota on pool {}; failing over",
                agent.name, agent.pool
            ),
        );
        Ok(DeferredEnd::Failover {
            pool: agent.pool.clone(),
            resets_at: f.resets_at,
        })
    }

    fn deferred_finished(&self, r: &Resume, a: Option<&Attempt>, status: &str, message: &str) {
        let mut ev = self.event(EventKind::DeferredFinished);
        ev.step = a.map(|a| a.step_index);
        ev.attempt = a.map(|a| a.id);
        ev.agent = a.map(|a| a.agent.clone());
        ev.status = Some(status.to_owned());
        ev.message = Some(message.to_owned());
        ev.approval = Some(r.approval.clone());
        self.publish(ev);
    }
}
