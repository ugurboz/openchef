//! Working on one step: attempts, retries, failover, and picking up an attempt a
//! previous daemon left running (§5.3, §7.2).

use std::time::Duration;

use openchef_core::{
    Attempt, AttemptStatus, Backend, SessionState, StepStatus, TaskStatus, TurnKind, TurnStatus,
};
use openchef_gitws::{StepCommit, Worktree};
use openchef_runtime::{Failure, FailureKind, SessionRef};
use openchef_store::{NewAttempt, StepChange};
use time::OffsetDateTime;

use crate::breakers::Progress;
use crate::engine::{CHANGED_NOTHING, Error, Run};
use crate::events::EventKind;
use crate::prompts::{
    chef_note, chef_prompt, confined_note, handoff_prompt, loop_prompt, recovery_prompt,
    rescue_prompt, resume_prompt, retry_prompt, stall_prompt, step_prompt, unchanged_prompt,
};
use crate::router::{Agent, NoAgent};
use crate::session::Live;
use crate::steer::Order;
use crate::turn::TurnEnd;
use crate::verify::{self, Outcome};

/// Restarts Chef may order on one step; later ones become messages (D-046).
pub(crate) const MAX_CHEF_RESTARTS: u32 = 3;

/// What the step loop does after an attempt.
pub(crate) enum AttemptEnd {
    /// Next step.
    Verified,
    /// Route to another pool and try again.
    Failover {
        pool: String,
        resets_at: Option<OffsetDateTime>,
        from: String,
        patch: Option<String>,
    },
    /// The task left running (`needs_attention`, `waiting_quota`).
    Parked,
    /// A carried-over attempt could not resume: start afresh.
    Restart,
    /// Chef restarted the step, on this agent when it named one (D-046).
    Steered(Option<(String, Option<String>)>),
    /// The routed agent could not start (its CLI or environment, not the task): route
    /// again without its pool (#320).
    CouldNotStart {
        pool: String,
        from: String,
        why: String,
    },
}

/// An attempt left running by a daemon that stopped mid-step (§5.3).
struct CarryOver {
    attempt: Attempt,
    agent: Agent,
    reference: SessionRef,
    /// The closed session row whose conversation continues.
    from: i64,
    seq: u32,
}

impl Run<'_> {
    pub(crate) fn total(&self) -> usize {
        self.steps.len()
    }

    /// Works on step `i` until it is verified (`true`) or the task is parked (`false`).
    pub(crate) async fn run_step(&mut self, i: usize) -> Result<bool, Error> {
        let index = self.steps[i].index;
        self.reread_request().await?;
        let left = self.running_attempt(index).await?;
        // A step commit is only made after verification passed, so a commit for a step
        // that is not verified yet means a crash came between the two: finish it.
        if self.adopt_commit(i, left.as_ref()).await? {
            return Ok(true);
        }
        if self.steps[i].status == StepStatus::Failed {
            self.step_to(i, StepStatus::Pending, StepChange::default())
                .await?;
        }
        if self.steps[i].status == StepStatus::Pending {
            self.step_to(i, StepStatus::Running, StepChange::default())
                .await?;
            let mut ev = self.event(EventKind::StepStarted);
            ev.step = Some(index);
            ev.message = Some(self.steps[i].title.clone());
            self.publish(ev);
        }
        // Feedback turns on this step across attempts, and the stagnation signals. The
        // retries spent are stored, so a daemon restart does not refill them (#253).
        let mut progress = Progress::default();
        progress.retries = self.steps[i].retries;
        let mut earliest_reset: Option<OffsetDateTime> = None;
        let (mut kind, mut msg) = (
            TurnKind::Prompt,
            step_prompt(&self.task, &self.steps[i], self.total()),
        );
        if let Some(first) = self.worker.as_mut().and_then(|w| w.first.take()) {
            (kind, msg) = first;
        }
        if let Some(advice) = self.e.board.advice(&self.task.id, index) {
            msg = rescue_prompt(&self.task, &self.steps[i], self.total(), &advice);
        }
        let mut carry = None;
        if let Some(a) = left {
            let (c, k, m) = self.carry_over(i, a).await?;
            (carry, kind, msg) = (c, k, m);
        }
        let mut chosen: Option<(String, Option<String>)> = None;
        loop {
            let named = chosen.take().and_then(|c| self.reassigned(c));
            let agent = match (&carry, named) {
                (Some(c), _) => c.agent.clone(),
                (None, Some(a)) => a,
                (None, None) => match self.routed(i, &progress.exclude) {
                    Ok(a) => a,
                    Err(no) => {
                        self.no_agent(no, earliest_reset).await?;
                        return Ok(false);
                    }
                },
            };
            let end = self
                .attempt(i, &agent, kind, &msg, &mut progress, carry.take())
                .await?;
            // A change told to an agent that stopped since is the next one's to hear.
            self.reread_request().await?;
            match end {
                AttemptEnd::Verified => return Ok(true),
                AttemptEnd::Parked => return Ok(false),
                end @ (AttemptEnd::Restart | AttemptEnd::Steered(_)) => {
                    if let AttemptEnd::Steered(to) = end {
                        progress.restart(); // the workspace was reset
                        chosen = to;
                    }
                    (kind, msg) = (
                        TurnKind::Prompt,
                        step_prompt(&self.task, &self.steps[i], self.total()),
                    );
                }
                AttemptEnd::CouldNotStart { pool, from, why } => {
                    progress.exclude.push(pool);
                    self.notice(
                        index,
                        None,
                        format!("{from} could not start ({why}); trying another agent"),
                    );
                }
                AttemptEnd::Failover {
                    pool,
                    resets_at,
                    from,
                    patch,
                } => {
                    progress.exclude.push(pool.clone());
                    progress.restart(); // the workspace was reset
                    if let Some(r) = resets_at {
                        earliest_reset = Some(earliest_reset.map_or(r, |e| e.min(r)));
                    }
                    let failed = progress.failed_check.as_ref();
                    (kind, msg) = self.hand_off(i, &from, &pool, patch.as_deref(), failed);
                }
            }
        }
    }

    /// The agent for step `i`. The task says so when Chef's pick cannot take it (D-108);
    /// with a pool in `exclude` it said why that agent stopped already.
    fn routed(&self, i: usize, exclude: &[String]) -> Result<Agent, NoAgent> {
        let (router, step) = (&self.e.cfg.router, &self.steps[i]);
        let agent = router.route(&self.task, step, exclude)?;
        if exclude.is_empty()
            && let Some((_, why)) = router.stands_in(&self.task, step)
        {
            let runs = agent.runs();
            self.notice(step.index, None, format!("{runs} takes this step: {why}"));
        }
        Ok(agent)
    }

    /// The next agent's turn after `from` ran out of quota on `pool`, told so.
    fn hand_off(
        &self,
        i: usize,
        from: &str,
        pool: &str,
        patch: Option<&str>,
        failed: Option<&Outcome>,
    ) -> (TurnKind, String) {
        self.notice(
            self.steps[i].index,
            None,
            format!("{from} is out of quota or rate limited on pool {pool}; failing over"),
        );
        let msg = handoff_prompt(
            &self.task,
            &self.steps[i],
            self.total(),
            from,
            &self.last_verified(i),
            patch,
            failed,
        );
        (TurnKind::Handoff, msg)
    }

    /// The implementer's attempt at a step still recorded as running (left by a daemon
    /// that stopped). A review left running is ended: it runs again after the next
    /// verification (D-038).
    pub(crate) async fn running_attempt(&self, step: u32) -> Result<Option<Attempt>, Error> {
        let attempts = self.store().attempts(&self.task.id).await?;
        let mut implementer = None;
        for a in attempts
            .into_iter()
            .filter(|a| a.step_index == step && a.status == AttemptStatus::Running)
        {
            if a.role == openchef_core::AttemptRole::Implement {
                implementer = Some(a);
            } else {
                drop(self.settle(&a).await?);
                self.store()
                    .end_attempt(
                        a.id,
                        AttemptStatus::Interrupted,
                        &format!("daemon restart during {}", a.role),
                    )
                    .await?;
            }
        }
        Ok(implementer)
    }

    /// Stops whatever an earlier daemon left of an attempt: kills a process that is
    /// somehow still alive, closes its sessions and ends turns left in flight. Returns
    /// the last session and the message of the interrupted turn, if any.
    pub(crate) async fn settle(
        &self,
        a: &Attempt,
    ) -> Result<(Option<openchef_core::Session>, Option<String>), Error> {
        let sessions = self.store().sessions(a.id).await?;
        let mut interrupted = None;
        for s in &sessions {
            if s.state != SessionState::Closed {
                crate::recover::kill_leftover(s)?;
                self.store().close_session(s.id).await?;
            }
            match self.store().in_flight_turn(s.id).await {
                Ok(turn) => {
                    interrupted = Some(turn.message.clone());
                    self.store()
                        .end_turn(turn.id, TurnStatus::Interrupted, "daemon restart")
                        .await?;
                }
                Err(e) if e.is_not_found() => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok((sessions.into_iter().last(), interrupted))
    }

    /// Prepares to continue an attempt left running by a previous daemon: its
    /// conversation resumes with the recovery note and the interrupted message. An
    /// attempt whose session never reported a native id cannot resume; it ends and the
    /// step starts a fresh attempt.
    async fn carry_over(
        &self,
        i: usize,
        a: Attempt,
    ) -> Result<(Option<CarryOver>, TurnKind, String), Error> {
        let fresh = step_prompt(&self.task, &self.steps[i], self.total());
        let (last, interrupted) = self.settle(&a).await?;
        let Some((last, native)) = last.and_then(|s| s.native_id.clone().map(|n| (s, n))) else {
            self.store()
                .end_attempt(
                    a.id,
                    AttemptStatus::Interrupted,
                    "daemon restart before the session started",
                )
                .await?;
            return Ok((None, TurnKind::Prompt, fresh));
        };
        let agent = self.agent_of(&a);
        let seq = self.next_session(a.id).await?;
        let mut ev = self.event(EventKind::Notice);
        ev.step = Some(self.steps[i].index);
        ev.attempt = Some(a.id);
        ev.agent = Some(agent.name.clone());
        ev.message = Some("resuming the session interrupted by a daemon restart".into());
        self.publish(ev);
        let prompt = recovery_prompt(&self.steps[i], interrupted.as_deref().unwrap_or(&fresh));
        let reference = SessionRef {
            runtime: last.runtime.clone(),
            id: native,
        };
        Ok((
            Some(CarryOver {
                attempt: a,
                agent,
                reference,
                from: last.id,
                seq,
            }),
            TurnKind::Recovery,
            prompt,
        ))
    }

    /// Marks step `i` verified if the branch already has its commit. A worker's step
    /// stays running: the merge queue verifies it (D-041).
    pub(crate) async fn adopt_commit(
        &mut self,
        i: usize,
        left: Option<&Attempt>,
    ) -> Result<bool, Error> {
        let index = self.steps[i].index;
        let Some(sha) = self
            .worktree()?
            .find_step_commit(self.base_commit(), self.task.id.as_str(), index)
            .await?
        else {
            return Ok(false);
        };
        if self.worker.is_some() {
            if let Some(a) = left {
                drop(self.settle(a).await?);
                self.store()
                    .end_attempt(a.id, AttemptStatus::Succeeded, "committed before a restart")
                    .await?;
            }
            return Ok(true);
        }
        if self.steps[i].status != StepStatus::Running {
            if self.steps[i].status == StepStatus::Failed {
                self.step_to(i, StepStatus::Pending, StepChange::default())
                    .await?;
            }
            self.step_to(i, StepStatus::Running, StepChange::default())
                .await?;
        }
        if let Some(a) = left {
            drop(self.settle(a).await?);
        }
        self.step_to(
            i,
            StepStatus::Verified,
            StepChange {
                verified_commit: Some(sha.clone()),
                count_retry: false,
            },
        )
        .await?;
        if let Some(a) = left {
            self.store()
                .end_attempt(a.id, AttemptStatus::Succeeded, "verified before a restart")
                .await?;
        }
        let mut ev = self.event(EventKind::StepFinished);
        ev.step = Some(index);
        ev.status = Some(StepStatus::Verified.to_string());
        ev.message = Some(format!("{sha} (found after a restart)"));
        self.publish(ev);
        Ok(true)
    }

    /// Parks the task: `waiting_quota` when a pool resets at a known time,
    /// `needs_attention` otherwise.
    pub(crate) async fn no_agent(
        &mut self,
        no: NoAgent,
        earliest_reset: Option<OffsetDateTime>,
    ) -> Result<(), Error> {
        match no.resume_at.or(earliest_reset) {
            Some(at) => {
                self.park(TaskStatus::WaitingQuota, &no.to_string(), Some(at))
                    .await
            }
            None => {
                self.park(TaskStatus::NeedsAttention, &no.to_string(), None)
                    .await
            }
        }
    }

    pub(crate) async fn step_to(
        &mut self,
        i: usize,
        to: StepStatus,
        change: StepChange,
    ) -> Result<(), Error> {
        let s = &self.steps[i];
        self.steps[i] = self
            .store()
            .transition_step(&self.task.id, s.index, s.status, to, change)
            .await?;
        Ok(())
    }

    /// One agent's work on step `i`: one session (resumed once after a crash) and as
    /// many turns as the retry budget allows.
    async fn attempt(
        &mut self,
        i: usize,
        agent: &Agent,
        kind: TurnKind,
        msg: &str,
        progress: &mut Progress,
        carry: Option<CarryOver>,
    ) -> Result<AttemptEnd, Error> {
        let index = self.steps[i].index;
        let (a, seq, live) = if let Some(c) = carry {
            match self
                .open_session(
                    &c.attempt,
                    agent,
                    Some(c.reference.clone()),
                    Some(c.from),
                    c.seq,
                )
                .await
            {
                Ok(live) => (c.attempt, c.seq, live),
                Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                Err(e) => {
                    let reason = format!("resume after restart failed: {e}");
                    self.store()
                        .end_attempt(c.attempt.id, AttemptStatus::Interrupted, &reason)
                        .await?;
                    self.attempt_ended(
                        index,
                        &c.attempt,
                        agent,
                        AttemptStatus::Interrupted,
                        &reason,
                    );
                    return Ok(AttemptEnd::Restart);
                }
            }
        } else {
            let a = self
                .store()
                .start_attempt(NewAttempt {
                    task_id: self.task.id.clone(),
                    step_index: index,
                    role: openchef_core::AttemptRole::Implement,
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
            // The label names what runs, not the agent's configured model (#528).
            ev.message = Some(agent.runs());
            self.publish(ev);
            match self.open_session(&a, agent, None, None, 1).await {
                Ok(live) => (a, 1, live),
                Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                // A routed step tries another agent; one the user pinned stops (#320).
                Err(e) if self.task.user_pin().is_none() => {
                    let why = e.to_string();
                    self.store()
                        .end_attempt(a.id, AttemptStatus::Failed, &why)
                        .await?;
                    self.attempt_ended(index, &a, agent, AttemptStatus::Failed, &why);
                    return Ok(AttemptEnd::CouldNotStart {
                        pool: agent.pool.clone(),
                        from: agent.name.clone(),
                        why,
                    });
                }
                Err(e) => {
                    return self
                        .give_up(
                            i,
                            &a,
                            None,
                            &format!("agent {} could not start: {e}", agent.name),
                        )
                        .await;
                }
            }
        };
        let mut live = Some(live);
        let result = self
            .attempt_turns(i, &a, agent, kind, msg, progress, seq, &mut live)
            .await;
        self.close_quietly(live, index, a.id).await;
        result
    }

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::many_single_char_names,
        reason = "the attempt loop of §7.2 in one place"
    )]
    async fn attempt_turns(
        &mut self,
        i: usize,
        a: &Attempt,
        agent: &Agent,
        kind: TurnKind,
        msg: &str,
        progress: &mut Progress,
        mut seq: u32,
        live: &mut Option<Live>,
    ) -> Result<AttemptEnd, Error> {
        let lim = self.e.cfg.limits;
        let index = self.steps[i].index;
        let (mut kind, mut msg) = (kind, msg.to_owned());
        let (mut rate_limits, mut resumed) = (0_u32, false);
        let mut ask_unchanged = !self.steps[i].files.is_empty();
        loop {
            let Some(l) = live.as_mut() else {
                return Err(Error::Session("the attempt has no session".into()));
            };
            match self.run_turn(l, a, agent, kind, &msg, None).await? {
                TurnEnd::Completed(_) => {
                    let outcome = self.verify(i).await?;
                    // The check can pass on the old code: a resumed turn (#599), or one
                    // of a step the plan expects changes from, that left the files as
                    // they were is asked once if the step is done. Not when a request of
                    // it was deferred: the agent would only ask for the same again.
                    if (kind == TurnKind::Recovery || ask_unchanged)
                        && outcome.as_ref().is_none_or(|o| o.passed)
                        && self.worktree()?.changed_for_commit().await?.is_empty()
                        && !self.deferred_since(a).await?
                    {
                        ask_unchanged = false;
                        (kind, msg) = (
                            TurnKind::Nudge,
                            unchanged_prompt(&self.task, &self.steps[i], self.total()),
                        );
                        continue;
                    }
                    match outcome {
                        None => return self.reviewed_commit(i, a, agent, live, progress).await,
                        Some(o) if o.passed => {
                            progress.passed();
                            return self.reviewed_commit(i, a, agent, live, progress).await;
                        }
                        Some(o) => {
                            if let Some(s) = self.failure_stagnates(&o, progress).await? {
                                return self.stagnated(i, a, agent, live.take(), s).await;
                            }
                            if !self
                                .retry(
                                    i,
                                    a,
                                    &mut progress.retries,
                                    &format!("verification {}", o.summary()),
                                )
                                .await?
                            {
                                let reason = format!(
                                    "step {index}: verification {} after {} retries",
                                    o.summary(),
                                    lim.max_retries
                                );
                                return self.give_up(i, a, live.take(), &reason).await;
                            }
                            (kind, msg) = (
                                TurnKind::Retry,
                                retry_prompt(&self.task, &self.steps[i], self.total(), &o),
                            );
                        }
                    }
                }
                end @ (TurnEnd::Loop | TurnEnd::Stall(_)) => {
                    let (why, next) = match &end {
                        TurnEnd::Loop => (
                            format!("the same tool call was repeated {} times", lim.loop_repeats),
                            loop_prompt(&self.task, &self.steps[i], self.total(), lim.loop_repeats),
                        ),
                        TurnEnd::Stall(why) => (
                            why.clone(),
                            stall_prompt(&self.task, &self.steps[i], self.total(), why),
                        ),
                        TurnEnd::Completed(_) | TurnEnd::Failed(_) | TurnEnd::Steered(_) => {
                            (String::new(), String::new())
                        }
                    };
                    if !self.retry(i, a, &mut progress.retries, &why).await? {
                        return self
                            .give_up(
                                i,
                                a,
                                live.take(),
                                &format!("step {index}: {why}, retries exhausted"),
                            )
                            .await;
                    }
                    (kind, msg) = (TurnKind::Nudge, next);
                }
                TurnEnd::Steered(Order::Message(text)) => {
                    // Chef's word is not a failure: it spends no retry.
                    self.reread_request().await?;
                    (kind, msg) = (
                        TurnKind::Nudge,
                        chef_prompt(&self.task, &self.steps[i], self.total(), &text),
                    );
                }
                TurnEnd::Steered(Order::Confine(reason)) => {
                    seq += 1;
                    match self.confine(a, agent, live, seq, &reason).await {
                        Ok(()) => {}
                        Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                        Err(e) => {
                            let why = format!(
                                "agent {} could not resume in the sandbox: {e}",
                                agent.name
                            );
                            return self.give_up(i, a, None, &why).await;
                        }
                    }
                    (kind, msg) = (
                        TurnKind::Nudge,
                        chef_prompt(
                            &self.task,
                            &self.steps[i],
                            self.total(),
                            &confined_note(&reason),
                        ),
                    );
                }
                TurnEnd::Steered(Order::Restart(reason) | Order::Reassign { reason, .. })
                    if progress.chef_restarts >= MAX_CHEF_RESTARTS =>
                {
                    // Restarts are bounded like any breaker (D-046); the agent goes on.
                    self.notice(
                        self.steps[i].index,
                        Some(a.id),
                        format!("Chef's restart refused: {MAX_CHEF_RESTARTS} already on this step"),
                    );
                    (kind, msg) = (
                        TurnKind::Nudge,
                        chef_prompt(&self.task, &self.steps[i], self.total(), &reason),
                    );
                }
                TurnEnd::Steered(Order::Restart(reason)) => {
                    progress.chef_restarts += 1;
                    return self.steered(i, a, agent, live.take(), &reason, None).await;
                }
                TurnEnd::Steered(Order::Reassign {
                    agent: to,
                    reason,
                    model,
                }) => {
                    progress.chef_restarts += 1;
                    return self
                        .steered(i, a, agent, live.take(), &reason, Some((to, model)))
                        .await;
                }
                TurnEnd::Failed(mut f) => match f.kind {
                    FailureKind::RateLimited
                        if rate_limits > 0
                            && self
                                .free_to_hand_over(i, agent, progress, Duration::ZERO)
                                .await? =>
                    {
                        // A short limit, not a spent quota: the pool is not out for long.
                        let soon = self.e.now() + lim.max_backoff;
                        f.resets_at = f.resets_at.or(Some(soon));
                        return self.exhausted(i, a, live.take(), agent, &f).await;
                    }
                    FailureKind::RateLimited if rate_limits < lim.rate_limit_retries => {
                        rate_limits += 1;
                        self.backoff(index, a, &f, rate_limits).await?;
                    }
                    FailureKind::RateLimited | FailureKind::QuotaExhausted => {
                        return self.exhausted(i, a, live.take(), agent, &f).await;
                    }
                    FailureKind::Crashed
                    | FailureKind::Protocol
                    | FailureKind::Interrupted
                    | FailureKind::Timeout => {
                        if resumed {
                            let reason = format!(
                                "agent {} failed twice ({}): {}",
                                agent.name,
                                f.kind.as_str(),
                                f.message
                            );
                            return self.give_up(i, a, live.take(), &reason).await;
                        }
                        resumed = true;
                        seq += 1;
                        let Some(old) = live.take() else {
                            return Err(Error::Session("the attempt has no session".into()));
                        };
                        match self
                            .resume(a, agent, old, seq, "resuming the session after a failure")
                            .await
                        {
                            Ok(l) => *live = Some(l),
                            Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                            Err(e) => {
                                return self
                                    .give_up(
                                        i,
                                        a,
                                        None,
                                        &format!("agent {} could not resume: {e}", agent.name),
                                    )
                                    .await;
                            }
                        }
                        (kind, msg) = (
                            TurnKind::Recovery,
                            resume_prompt(&self.task, &self.steps[i], self.total()),
                        );
                    }
                    FailureKind::Auth => {
                        let reason = format!(
                            "agent {} ({}) is not logged in; run `{}` to log in, then `openchef retry {}`: {}",
                            agent.name, agent.runtime, agent.runtime, self.task.id, f.message
                        );
                        return self.give_up(i, a, live.take(), &reason).await;
                    }
                    // Nothing is lost, and one refusal must not stop the whole task (D-162).
                    FailureKind::NotInPlan
                        if self
                            .free_to_hand_over(i, agent, progress, lim.max_backoff)
                            .await? =>
                    {
                        let why = f.message;
                        self.close_quietly(live.take(), index, a.id).await;
                        self.store()
                            .end_attempt(a.id, AttemptStatus::Failed, &why)
                            .await?;
                        self.attempt_ended(index, a, agent, AttemptStatus::Failed, &why);
                        return Ok(AttemptEnd::CouldNotStart {
                            pool: agent.pool.clone(),
                            from: agent.name.clone(),
                            why,
                        });
                    }
                    // Not a login: signing in again does not help (#594).
                    FailureKind::NotInPlan => {
                        let reason = format!(
                            "agent {} ({}): the account's plan does not include {}; {}, or change the plan, then `openchef retry {}`: {}",
                            agent.name,
                            agent.runtime,
                            agent.model.as_deref().map_or_else(
                                || "its model".to_owned(),
                                |m| format!("the model {m}")
                            ),
                            other_model(&agent.runtime),
                            self.task.id,
                            f.message
                        );
                        return self.give_up(i, a, live.take(), &reason).await;
                    }
                    FailureKind::ContextOverflow | FailureKind::Unknown => {
                        let reason = format!(
                            "agent {} failed ({}): {}",
                            agent.name,
                            f.kind.as_str(),
                            f.message
                        );
                        return self.give_up(i, a, live.take(), &reason).await;
                    }
                },
            }
        }
    }

    /// Whether `agent` may hand step `i` over at once (D-124): it changed no file yet, so
    /// nothing is lost, and an agent on another pool can take the step within `wait`.
    async fn free_to_hand_over(
        &self,
        i: usize,
        agent: &Agent,
        progress: &Progress,
        wait: Duration,
    ) -> Result<bool, Error> {
        let mut exclude = progress.exclude.clone();
        exclude.push(agent.pool.clone());
        let other = self
            .e
            .cfg
            .router
            .route(&self.task, &self.steps[i], &exclude);
        let soon = self.e.now() + wait;
        let free = other
            .err()
            .is_none_or(|no| no.resume_at.is_some_and(|at| at <= soon));
        Ok(free && self.worktree()?.changed().await?.is_empty())
    }

    /// The request as it stands now: the user may have changed it since (D-111).
    pub(crate) async fn reread_request(&mut self) -> Result<(), Error> {
        self.task.prompt = self.store().task(&self.task.id).await?.prompt;
        Ok(())
    }

    /// Chef's reassign: its agent, with the model it chose where allowed (D-092).
    pub(crate) fn reassigned(&self, (name, model): (String, Option<String>)) -> Option<Agent> {
        let a = self.e.cfg.router.agent_named(&name)?;
        Some(match model {
            Some(m) => Agent {
                model: Some(m),
                ..a
            },
            None => a,
        })
    }

    /// Chef restarts the step (D-046): the attempt ends, its unverified work is
    /// discarded, and the step routes again — to `to` when Chef named an agent.
    async fn steered(
        &mut self,
        i: usize,
        a: &Attempt,
        agent: &Agent,
        live: Option<Live>,
        reason: &str,
        to: Option<(String, Option<String>)>,
    ) -> Result<AttemptEnd, Error> {
        let index = self.steps[i].index;
        self.close_quietly(live, index, a.id).await;
        self.ensure_active().await?;
        let wt = self.worktree()?;
        // In the user's own folder (D-049) the work stays: a reset would also revert
        // what the user changed there since the last verified state.
        let why = if wt.in_place() {
            format!("restarted by Chef, work kept in the folder: {reason}")
        } else {
            wt.reset_to(&self.last_verified(i)).await?;
            format!("restarted by Chef: {reason}")
        };
        self.store()
            .end_attempt(a.id, AttemptStatus::Interrupted, &why)
            .await?;
        self.attempt_ended(index, a, agent, AttemptStatus::Interrupted, &why);
        Ok(AttemptEnd::Steered(to))
    }

    /// Spends one retry of the step's budget; `false` when none is left.
    pub(crate) async fn retry(
        &mut self,
        i: usize,
        a: &Attempt,
        retries: &mut u32,
        why: &str,
    ) -> Result<bool, Error> {
        let max = self.e.cfg.limits.max_retries;
        if *retries >= max {
            return Ok(false);
        }
        *retries += 1;
        self.step_to(
            i,
            StepStatus::Running,
            StepChange {
                verified_commit: None,
                count_retry: true,
            },
        )
        .await?;
        self.notice(
            self.steps[i].index,
            Some(a.id),
            format!("retry {retries} of {max}: {why}"),
        );
        Ok(true)
    }

    /// As [`Run::run_turn`] once the step's implementing is over (a fix, an escalation):
    /// Chef's word and the move into the sandbox (D-085) join the prompt, which is sent
    /// again, in the sandbox after a move.
    pub(crate) async fn late_turn(
        &mut self,
        live: &mut Option<Live>,
        a: &Attempt,
        agent: &Agent,
        kind: TurnKind,
        msg: &str,
    ) -> Result<TurnEnd, Error> {
        let mut msg = msg.to_owned();
        loop {
            let Some(l) = live.as_mut() else {
                return Err(Error::Session("the attempt has no session".into()));
            };
            match self.run_turn(l, a, agent, kind, &msg, None).await? {
                TurnEnd::Steered(Order::Message(text)) => msg = chef_note(&msg, &text),
                TurnEnd::Steered(Order::Confine(reason)) => {
                    let seq = self.next_session(a.id).await?;
                    match self.confine(a, agent, live, seq, &reason).await {
                        Ok(()) => msg = chef_note(&msg, &confined_note(&reason)),
                        Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
                        Err(e) => {
                            return Ok(TurnEnd::Failed(Failure::new(
                                FailureKind::Crashed,
                                format!("could not resume in the sandbox: {e}"),
                            )));
                        }
                    }
                }
                end @ (TurnEnd::Completed(_)
                | TurnEnd::Failed(_)
                | TurnEnd::Loop
                | TurnEnd::Stall(_)
                | TurnEnd::Steered(Order::Restart(_) | Order::Reassign { .. })) => {
                    return Ok(end);
                }
            }
        }
    }

    /// The number of the attempt's next session.
    async fn next_session(&self, attempt: i64) -> Result<u32, Error> {
        Ok(u32::try_from(self.store().sessions(attempt).await?.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1))
    }

    /// Moves the attempt's session into the OS sandbox (D-085): the task row already
    /// says so; this run follows and the session resumes there with its work.
    pub(crate) async fn confine(
        &mut self,
        a: &Attempt,
        agent: &Agent,
        live: &mut Option<Live>,
        seq: u32,
        reason: &str,
    ) -> Result<(), Error> {
        self.task.backend = openchef_core::Backend::Sandbox;
        let Some(old) = live.take() else {
            return Err(Error::Session("the attempt has no session".into()));
        };
        let why = format!("continuing the session in the sandbox: {reason}");
        *live = Some(self.resume(a, agent, old, seq, &why).await?);
        Ok(())
    }

    /// `task` with the backend its row has now: a task can move into the sandbox while
    /// it runs (D-085), and every later session and check follows the row.
    pub(crate) async fn followed(
        &self,
        task: &openchef_core::Task,
    ) -> Result<openchef_core::Task, Error> {
        let mut out = task.clone();
        out.backend = self.store().task(&task.id).await?.backend;
        Ok(out)
    }

    /// Closes the crashed session and continues its conversation in a new process.
    pub(crate) async fn resume(
        &self,
        a: &Attempt,
        agent: &Agent,
        old: Live,
        seq: u32,
        why: &str,
    ) -> Result<Live, Error> {
        let reference = old.session.session_ref().clone();
        let from = old.row;
        if let Err(e) = self.close_session(old).await {
            self.notice(a.step_index, Some(a.id), e.to_string());
        }
        let mut ev = self.event(EventKind::Notice);
        ev.step = Some(a.step_index);
        ev.attempt = Some(a.id);
        ev.agent = Some(agent.name.clone());
        ev.message = Some(why.to_owned());
        self.publish(ev);
        self.open_session(a, agent, Some(reference), Some(from), seq)
            .await
    }

    pub(crate) async fn backoff(
        &self,
        step: u32,
        a: &Attempt,
        f: &Failure,
        n: u32,
    ) -> Result<(), Error> {
        let mut wait = Duration::from_secs(30).saturating_mul(1 << (n - 1).min(10));
        if let Some(reset) = f.resets_at {
            let until = reset - self.e.now();
            if until.is_positive() {
                wait = Duration::try_from(until).unwrap_or(wait);
            }
        }
        let wait = wait.min(self.e.cfg.limits.max_backoff);
        self.notice(
            step,
            Some(a.id),
            format!("rate limited; waiting {}s", wait.as_secs()),
        );
        self.e.sleep(wait, self.shutdown).await
    }

    /// Runs the step's verification command; `None` when the step has none.
    pub(crate) async fn verify(&self, i: usize) -> Result<Option<Outcome>, Error> {
        self.verify_in(&self.task, &self.steps[i], &self.worktree()?.path)
            .await
    }

    /// Runs `s`'s verification in `dir`, which is `task`'s worktree (a team worker's
    /// for the merge queue), confined when `task` is sandboxed.
    pub(crate) async fn verify_in(
        &self,
        task: &openchef_core::Task,
        s: &openchef_core::Step,
        dir: &std::path::Path,
    ) -> Result<Option<Outcome>, Error> {
        let Some(command) = s.verify.clone() else {
            return Ok(None);
        };
        let task = &self.followed(task).await?;
        // Every command but those of a plan the user approved on screen (#309) was
        // written by an agent that reads the repository and may be steered by it: the
        // planner's, and since `openchef run` is gone (D-080) a run's and a task's own
        // `verify` too, which Chef passes (#400). Those run only when the check allows (a
        // critical one after Chef allows it, D-094).
        if !task.plan_approved_by_user
            && let Some(check) = &self.e.cfg.check_verify
            && let Err(why) = check(task, &command, self.shutdown).await
        {
            // A wait for Chef cut short by the daemon stopping is not a refusal.
            if self.shutdown.is_cancelled() {
                return Err(Error::Shutdown);
            }
            return Err(Error::VerifyRefused(format!(
                "step {}: OpenChef did not run the verification command `{command}`: {why}. \
                 A command an agent wrote runs only when it is read-only, routine or \
                 allowed by Chef; run it yourself if you trust it",
                s.index
            )));
        }
        let mut ev = self.event(EventKind::VerifyStarted);
        ev.step = Some(s.index);
        ev.message = Some(command.clone());
        self.publish(ev);
        let mut spec = verify::Spec {
            command,
            dir: dir.to_path_buf(),
            env: self.e.cfg.verify_env.clone(),
            timeout: Some(self.e.cfg.limits.verify_timeout),
            max_output: None,
            confine: None,
        };
        if task.backend == Backend::Sandbox {
            let Some(confine_for) = &self.e.cfg.confine_verify else {
                // Fail closed: a sandboxed task never verifies unconfined.
                return Err(Error::Config(
                    "this daemon has no sandbox for verification".into(),
                ));
            };
            let (confine, extra) = confine_for(task).map_err(Error::Config)?;
            spec.env.retain(|(k, _)| !extra.iter().any(|(e, _)| e == k));
            spec.env.extend(extra);
            spec.confine = Some(confine);
        }
        let outcome = match verify::run(&spec, self.shutdown).await {
            Ok(o) => o,
            Err(verify::Error::Cancelled { .. }) => return Err(Error::Shutdown),
            Err(e) => return Err(e.into()),
        };
        let mut ev = self.event(EventKind::VerifyFinished);
        ev.step = Some(s.index);
        ev.verify = Some(outcome.clone());
        self.publish(ev);
        Ok(Some(outcome))
    }

    /// Whether a request of the task was deferred since attempt `a` began.
    async fn deferred_since(&self, a: &Attempt) -> Result<bool, Error> {
        let deferred = openchef_store::ApprovalFilter {
            task: Some(self.task.id.clone()),
            deferred: true,
            ..openchef_store::ApprovalFilter::default()
        };
        let deferred = self.store().approvals(deferred).await?;
        Ok(deferred.iter().any(|r| r.created_at >= a.started_at))
    }

    /// Records a verified step: git commit, then step verified, then attempt
    /// succeeded. A replay after a crash finds the existing commit by its trailers.
    pub(crate) async fn commit(
        &mut self,
        i: usize,
        a: &Attempt,
        agent: &Agent,
    ) -> Result<AttemptEnd, Error> {
        let index = self.steps[i].index;
        self.ensure_active().await?;
        let step = StepCommit {
            task: self.task.id.to_string(),
            step: index,
            agent: agent.name.clone(),
            pool: agent.pool.clone(),
            subject: self.steps[i].title.clone(),
        };
        if let Some(why) = self.outgrown(index).await? {
            return self.give_up(i, a, None, &why).await;
        }
        let inside = self.worktree()?.repositories_inside().await?;
        if !inside.is_empty() {
            let why = format!(
                "step {index} was not committed: {} is a git repository of its own, and git \
                 cannot commit its files here; remove the .git folder in it (or the whole \
                 folder) in {}, then `openchef retry {}`",
                inside.join(", "),
                self.worktree()?.path.display(),
                self.task.id
            );
            return self.give_up(i, a, None, &why).await;
        }
        let wt = self.worktree()?;
        let unchanged =
            !self.steps[i].files.is_empty() && wt.changed_for_commit().await?.is_empty();
        let sha = wt.commit_step(self.base_commit(), &step).await?;
        let end = |word: &str| {
            if unchanged {
                format!("{word}; {CHANGED_NOTHING}")
            } else {
                word.to_owned()
            }
        };
        if self.worker.is_some() {
            // The step stays running until the merge queue integrates it (D-041).
            self.store()
                .end_attempt(a.id, AttemptStatus::Succeeded, &end("committed"))
                .await?;
            self.attempt_ended(index, a, agent, AttemptStatus::Succeeded, &end("committed"));
            self.notice(
                index,
                Some(a.id),
                format!(
                    "committed {}; waiting to be integrated",
                    crate::prompts::short(&sha)
                ),
            );
            return Ok(AttemptEnd::Verified);
        }
        self.step_to(
            i,
            StepStatus::Verified,
            StepChange {
                verified_commit: Some(sha.clone()),
                count_retry: false,
            },
        )
        .await?;
        self.store()
            .end_attempt(a.id, AttemptStatus::Succeeded, &end("verified"))
            .await?;
        self.attempt_ended(index, a, agent, AttemptStatus::Succeeded, &end("verified"));
        let mut ev = self.event(EventKind::StepFinished);
        ev.step = Some(index);
        ev.status = Some(StepStatus::Verified.to_string());
        ev.message = Some(sha);
        self.publish(ev);
        Ok(AttemptEnd::Verified)
    }

    /// Why step `index` cannot be committed in a folder task's folder that grew past the
    /// size guard since its baseline (#105), or `None`. A replay that finds the step's
    /// commit already made needs no check.
    pub(crate) async fn outgrown(&self, index: u32) -> Result<Option<String>, Error> {
        let wt = self.worktree()?;
        if !wt.in_place()
            || wt
                .find_step_commit(self.base_commit(), self.task.id.as_str(), index)
                .await?
                .is_some()
        {
            return Ok(None);
        }
        Ok(self.folder_outgrown().await?.map(|why| {
            format!(
                "step {index} was not committed: {why} now; remove what it does not need or add it to .gitignore, then `openchef retry {}`",
                self.task.id
            )
        }))
    }

    /// Why a folder task's folder has grown past the size guard since its baseline, or
    /// `None` (always for a task worktree). A stopping daemon stops the count (#105).
    pub(crate) async fn folder_outgrown(&self) -> Result<Option<String>, Error> {
        match self.worktree()?.outgrown(self.shutdown).await {
            Ok(why) => Ok(why),
            Err(openchef_gitws::Error::Cancelled) => Err(Error::Shutdown),
            Err(e) => Err(e.into()),
        }
    }

    /// Saves the attempt's partial work as a patch, resets the workspace to the last
    /// verified commit and ends the attempt so the step can fail over (§7.2).
    pub(crate) async fn exhausted(
        &mut self,
        i: usize,
        a: &Attempt,
        live: Option<Live>,
        agent: &Agent,
        f: &Failure,
    ) -> Result<AttemptEnd, Error> {
        let index = self.steps[i].index;
        self.close_quietly(live, index, a.id).await;
        self.ensure_active().await?;
        // The attempt id keeps patches of several failovers apart, and lets a replay of
        // this attempt (a crash after the reset) find the patch it saved.
        let wt = self.worktree()?;
        let (abs, rel) = patch_path(wt, &format!("step-{index}-{}-{}.patch", agent.name, a.id));
        // The patch stages every change, so a folder grown past the size guard would be
        // hashed into its shadow and copied into the patch: none is saved (#105).
        let saved = if self.folder_outgrown().await?.is_some() {
            abs.exists()
        } else {
            wt.capture_patch(&abs).await? || abs.exists()
        };
        // In the user's own folder (D-049) the next agent continues in place: a reset
        // would also revert what the user changed there since the last verified state.
        if !wt.in_place() {
            wt.reset_to(&self.last_verified(i)).await?;
        }
        self.store()
            .end_attempt(a.id, AttemptStatus::FailedOver, f.kind.as_str())
            .await?;
        if let Some(cb) = &self.e.cfg.pool_exhausted {
            cb(&agent.pool, f.resets_at);
        }
        self.attempt_ended(index, a, agent, AttemptStatus::FailedOver, &f.message);
        Ok(AttemptEnd::Failover {
            pool: agent.pool.clone(),
            resets_at: f.resets_at,
            from: agent.name.clone(),
            patch: saved.then_some(rel),
        })
    }

    /// Fails the attempt and the step and parks the task for a human.
    pub(crate) async fn give_up(
        &mut self,
        i: usize,
        a: &Attempt,
        live: Option<Live>,
        reason: &str,
    ) -> Result<AttemptEnd, Error> {
        let index = self.steps[i].index;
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
        self.step_to(i, StepStatus::Failed, StepChange::default())
            .await?;
        let mut ev = self.event(EventKind::StepFinished);
        ev.step = Some(index);
        ev.status = Some(StepStatus::Failed.to_string());
        ev.message = Some(reason.to_owned());
        self.publish(ev);
        self.park(TaskStatus::NeedsAttention, reason, None).await?;
        Ok(AttemptEnd::Parked)
    }

    pub(crate) fn attempt_ended(
        &self,
        step: u32,
        a: &Attempt,
        agent: &Agent,
        status: AttemptStatus,
        message: &str,
    ) {
        let mut ev = self.event(EventKind::AttemptEnded);
        ev.step = Some(step);
        ev.attempt = Some(a.id);
        ev.agent = Some(agent.name.clone());
        ev.status = Some(status.to_string());
        ev.message = Some(message.to_owned());
        self.publish(ev);
        self.e.board.clear(a.id);
    }
}

/// Where a failover patch named `name` goes, and how the agent is told to find it:
/// relative inside a task worktree, absolute beside a shadow (D-049), which keeps the
/// user's folder clean.
pub(crate) fn patch_path(wt: &Worktree, name: &str) -> (std::path::PathBuf, String) {
    let abs = wt.control_dir().join("patches").join(name);
    // Inside the worktree the agent gets a `/`-separated relative path on every OS,
    // as before folder tasks; outside it, the absolute path as the OS writes it.
    let shown = abs.strip_prefix(&wt.path).map_or_else(
        |_| abs.display().to_string(),
        |r| {
            r.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        },
    );
    (abs, shown)
}

/// Where the user picks another model for an agent whose plan lacks its own (#594).
/// `/model` lists no models for an ACP agent (#632).
fn other_model(runtime: &str) -> &'static str {
    if runtime == "acp" {
        "set `model` on its agent in config.toml, or ask Chef for another model"
    } else {
        "choose another model for it in /model"
    }
}

#[cfg(test)]
mod tests {
    /// #632: an ACP agent's advice does not send the user to `/model`.
    #[test]
    fn an_acp_agent_gets_another_model_in_its_config() {
        assert!(super::other_model("acp").contains("config.toml"));
        assert!(super::other_model("claude").contains("/model"));
    }
}
