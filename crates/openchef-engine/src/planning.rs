//! The plan phase of a pipeline task (§7.5 phase 1, D-037): a planner agent, in `plan`
//! mode, answers with a plan; OpenChef validates it, allows one repair turn, stores it
//! and waits for the user's approval.

use openchef_core::{
    Attempt, AttemptRole, AttemptStatus, Step, StepStatus, Task, TaskStatus, TurnKind,
};
use openchef_runtime::FailureKind;
use openchef_store::NewAttempt;
use time::OffsetDateTime;

use crate::engine::{Error, Run};
use crate::events::EventKind;
use crate::plan::{self, Plan};
use crate::router::Agent;
use crate::session::Live;
use crate::steer::Order;
use crate::step::MAX_CHEF_RESTARTS;
use crate::turn::TurnEnd;

/// How a planning attempt ended.
enum Planned {
    /// A valid plan.
    Plan(Plan),
    /// The task was parked (failure); the engine run ends.
    Parked,
    /// The planner ran out of quota on `pool`; planning moves to another pool.
    Failover {
        pool: String,
        resets_at: Option<OffsetDateTime>,
    },
    /// The planner went silent, crashed, kept repeating itself or runs a model its
    /// account lacks; another pool plans.
    Stuck { pool: String, why: String },
    /// Chef moved planning to this agent, with the model it chose.
    Moved(String, Option<String>),
}

/// The routing request for `task`'s planner: the task's importance, no files.
pub(crate) fn planning_step(task: &Task, now: OffsetDateTime) -> Step {
    Step {
        task_id: task.id.clone(),
        index: 0,
        title: "plan".into(),
        prompt: task.prompt.clone(),
        files: Vec::new(),
        builds_on: Vec::new(),
        cli: None,
        verify: None,
        importance: task.importance,
        status: StepStatus::Pending,
        retries: 0,
        verified_commit: None,
        updated_at: now,
    }
}

impl Run<'_> {
    /// Plans the task; `Ok(false)` when it stopped (awaiting approval or parked). A
    /// planner out of quota hands planning to the next pool, in a new conversation (a
    /// plan has no partial work to keep); the task waits for quota when none is left.
    pub(crate) async fn plan(&mut self) -> Result<bool, Error> {
        self.settle_planning().await?;
        // D-101: a council plans first; it falls back to one planner when it cannot.
        if self.task.council && self.convene().await? {
            return Ok(false);
        }
        let mut exclude: Vec<String> = Vec::new();
        let mut earliest_reset: Option<OffsetDateTime> = None;
        let mut stuck: Option<String> = None;
        let mut chosen: Option<(String, Option<String>)> = None;
        let mut moves = 0;
        loop {
            let named = chosen.take().and_then(|c| self.reassigned(c));
            let routed = named.map_or_else(
                || {
                    self.e
                        .cfg
                        .router
                        .route(&self.task, &self.planning_step(), &exclude)
                },
                Ok,
            );
            let agent = match (routed, &stuck) {
                (Ok(a), _) => a,
                // No quota to wait for: nobody else can plan this.
                (Err(_), Some(why)) if earliest_reset.is_none() => {
                    self.park(TaskStatus::NeedsAttention, why, None).await?;
                    return Ok(false);
                }
                (Err(no), _) => {
                    self.no_agent(no, earliest_reset).await?;
                    return Ok(false);
                }
            };
            match self.planning_attempt(&agent).await? {
                Some(Planned::Failover { pool, resets_at }) => {
                    if let Some(r) = resets_at {
                        earliest_reset = Some(earliest_reset.map_or(r, |e| e.min(r)));
                    }
                    self.notice(
                        0,
                        None,
                        format!(
                            "planner {} ran out of quota on pool {pool}; failing over",
                            agent.name
                        ),
                    );
                    exclude.push(pool);
                }
                Some(Planned::Stuck { pool, why }) => {
                    self.notice(0, None, format!("{why}; trying another agent"));
                    stuck = Some(why);
                    exclude.push(pool);
                }
                // Bounded like a step's restarts (D-046).
                Some(Planned::Moved(to, model)) if moves < MAX_CHEF_RESTARTS => {
                    moves += 1;
                    chosen = Some((to, model));
                }
                Some(Planned::Moved(..)) => exclude.push(agent.pool.clone()),
                Some(Planned::Plan(_) | Planned::Parked) | None => return Ok(false),
            }
        }
    }

    /// One planner's attempt: `Some(Failover)` when it ran out of quota, `None` when the
    /// plan was stored or the task parked.
    async fn planning_attempt(&mut self, agent: &Agent) -> Result<Option<Planned>, Error> {
        let a = self
            .store()
            .start_attempt(NewAttempt {
                task_id: self.task.id.clone(),
                step_index: 0,
                role: AttemptRole::Plan,
                agent: agent.name.clone(),
                runtime: agent.runtime.clone(),
                model: agent.model.clone().unwrap_or_default(),
                pool: agent.pool.clone(),
            })
            .await?;
        let mut ev = self.event(EventKind::AttemptStarted);
        ev.step = Some(0);
        ev.attempt = Some(a.id);
        ev.agent = Some(agent.name.clone());
        // The label names what runs, not the agent's configured model (#528).
        ev.message = Some(agent.runs());
        self.publish(ev);
        let mut live = match self.open_session(&a, agent, None, None, 1).await {
            Ok(live) => Some(live),
            Err(e) if e.stopped() || self.shutdown.is_cancelled() => return Err(e),
            Err(e) => {
                let why = format!("planner {} could not start: {e}", agent.name);
                return self.planning_failed(&a, None, &why).await.map(|()| None);
            }
        };
        let planned = match self.planning_turns(&a, agent, &mut live).await {
            // The council runs while the planner's session is open: it revises there.
            Ok(Planned::Plan(p)) => {
                // Its plan is made: a move now would be lost in the critics' rounds.
                let _held = self.e.board.hold(a.id);
                self.council(&a, agent, &mut live, p)
                    .await
                    .map(Planned::Plan)
            }
            other => other,
        };
        self.close_quietly(live, 0, a.id).await;
        match planned? {
            Planned::Parked => Ok(None),
            Planned::Plan(p) => self.store_plan(&a, &p).await.map(|()| None),
            elsewhere @ (Planned::Failover { .. } | Planned::Stuck { .. } | Planned::Moved(..)) => {
                Ok(Some(elsewhere))
            }
        }
    }

    /// The routing request for the planner: the task's importance, no files.
    pub(crate) fn planning_step(&self) -> Step {
        planning_step(&self.task, self.e.now())
    }

    /// Ends whatever a previous daemon left of planning (the planner's and the critics'
    /// attempts at step 0); planning starts again in a new conversation (a plan is cheap
    /// to redo and has no partial work to keep).
    async fn settle_planning(&self) -> Result<(), Error> {
        let left: Vec<Attempt> = self
            .store()
            .attempts(&self.task.id)
            .await?
            .into_iter()
            .filter(|a| a.step_index == 0 && a.status == AttemptStatus::Running)
            .collect();
        for a in left {
            drop(self.settle(&a).await?);
            self.store()
                .end_attempt(
                    a.id,
                    AttemptStatus::Interrupted,
                    &format!("daemon restart while planning ({})", a.role),
                )
                .await?;
        }
        Ok(())
    }

    /// The planner's instructions for this task.
    pub(crate) async fn planner_prompt(&self) -> String {
        let lessons = match &self.e.cfg.lessons {
            Some(lessons) => lessons(&self.task).await,
            None => String::new(),
        };
        plan::planner_prompt(
            &self.task.prompt,
            self.task.verify.as_deref(),
            self.task.mode,
            self.task.backend == openchef_core::Backend::Sandbox,
            &lessons,
            &self.e.cfg.router.clis(),
        )
    }

    /// The planning turn and, on an invalid answer, the one repair turn.
    async fn planning_turns(
        &mut self,
        a: &Attempt,
        agent: &Agent,
        live: &mut Option<Live>,
    ) -> Result<Planned, Error> {
        let schema = plan::schema();
        let (mut kind, mut msg) = (TurnKind::Prompt, self.planner_prompt().await);
        for turn in 0..2 {
            let Some(l) = live.as_mut() else {
                return Err(Error::Session("the planning attempt has no session".into()));
            };
            let end = self
                .run_turn(l, a, agent, kind, &msg, Some(&schema))
                .await?;
            let result = match end {
                TurnEnd::Completed(r) => r,
                TurnEnd::Failed(f)
                    if matches!(
                        f.kind,
                        FailureKind::QuotaExhausted | FailureKind::RateLimited
                    ) =>
                {
                    if let Some(cb) = &self.e.cfg.pool_exhausted {
                        cb(&agent.pool, f.resets_at);
                    }
                    self.store()
                        .end_attempt(a.id, AttemptStatus::FailedOver, f.kind.as_str())
                        .await?;
                    self.attempt_ended(0, a, agent, AttemptStatus::FailedOver, &f.message);
                    return Ok(Planned::Failover {
                        pool: agent.pool.clone(),
                        resets_at: f.resets_at,
                    });
                }
                TurnEnd::Failed(f) => {
                    let why = format!(
                        "planner {} failed ({}): {}",
                        agent.name,
                        f.kind.as_str(),
                        f.message
                    );
                    // A CLI that broke off, or whose account lacks the model, says nothing
                    // about the task: another one plans. One that answers no interrupt
                    // either ends here too.
                    if matches!(
                        f.kind,
                        FailureKind::NotInPlan
                            | FailureKind::Crashed
                            | FailureKind::Protocol
                            | FailureKind::Interrupted
                            | FailureKind::Timeout
                    ) {
                        return self.stuck(a, agent, why).await;
                    }
                    self.planning_failed(a, live.take(), &why).await?;
                    return Ok(Planned::Parked);
                }
                TurnEnd::Steered(Order::Reassign {
                    agent: to,
                    reason,
                    model,
                }) => {
                    let why = format!("planning moved to {to} by Chef: {reason}");
                    self.planning_ended(a, AttemptStatus::Interrupted, &why)
                        .await?;
                    return Ok(Planned::Moved(to, model));
                }
                TurnEnd::Loop | TurnEnd::Stall(_) | TurnEnd::Steered(_) => {
                    let why = format!("planner {} stopped making progress", agent.name);
                    return self.stuck(a, agent, why).await;
                }
            };
            match plan::parse(result.structured.as_ref(), &result.final_text) {
                Ok(p) => return Ok(Planned::Plan(p)),
                Err(problems) if turn == 0 => {
                    self.notice(
                        0,
                        Some(a.id),
                        format!(
                            "the plan is not valid; asking once to repair it: {}",
                            problems.join("; ")
                        ),
                    );
                    (kind, msg) = (TurnKind::Retry, plan::repair_prompt(&problems));
                }
                Err(problems) => {
                    let raw = result
                        .structured
                        .as_ref()
                        .map_or_else(|| result.final_text.clone(), ToString::to_string);
                    self.notice(0, Some(a.id), format!("the planner's last answer:\n{raw}"));
                    let why = format!(
                        "the plan is still not valid after a repair turn: {}",
                        problems.join("; ")
                    );
                    self.planning_failed(a, live.take(), &why).await?;
                    return Ok(Planned::Parked);
                }
            }
        }
        Err(Error::Session("planning ended without an answer".into()))
    }

    /// Ends the attempt as failed and parks the task for the user.
    async fn planning_failed(
        &mut self,
        a: &Attempt,
        live: Option<Live>,
        why: &str,
    ) -> Result<(), Error> {
        self.close_quietly(live, 0, a.id).await;
        self.planning_ended(a, AttemptStatus::Failed, why).await?;
        self.park(TaskStatus::NeedsAttention, why, None).await
    }

    /// Ends a planner's attempt that broke off; another pool plans.
    async fn stuck(&self, a: &Attempt, agent: &Agent, why: String) -> Result<Planned, Error> {
        self.planning_ended(a, AttemptStatus::Failed, &why).await?;
        Ok(Planned::Stuck {
            pool: agent.pool.clone(),
            why,
        })
    }

    /// Ends the planner's attempt, which gave no plan.
    async fn planning_ended(
        &self,
        a: &Attempt,
        status: AttemptStatus,
        why: &str,
    ) -> Result<(), Error> {
        self.store().end_attempt(a.id, status, why).await?;
        let mut ev = self.event(EventKind::AttemptEnded);
        ev.step = Some(0);
        ev.attempt = Some(a.id);
        ev.agent = Some(a.agent.clone());
        ev.status = Some(status.to_string());
        ev.message = Some(why.to_owned());
        self.publish(ev);
        Ok(())
    }

    /// Stores a valid plan and hands the task to the user.
    pub(crate) async fn store_plan(&mut self, a: &Attempt, p: &Plan) -> Result<(), Error> {
        self.steps = self
            .store()
            .set_plan(&self.task.id, p.steps(&self.task.id, self.e.now()))
            .await?;
        self.store()
            .end_attempt(a.id, AttemptStatus::Succeeded, "planned")
            .await?;
        let mut ev = self.event(EventKind::AttemptEnded);
        ev.step = Some(0);
        ev.attempt = Some(a.id);
        ev.agent = Some(a.agent.clone());
        ev.status = Some(AttemptStatus::Succeeded.to_string());
        ev.message = Some(format!("planned {} step(s)", p.steps.len()));
        self.publish(ev);
        self.set_status(
            TaskStatus::AwaitingApproval,
            &format!(
                "plan ready: {} ({} step{})",
                p.title,
                p.steps.len(),
                if p.steps.len() == 1 { "" } else { "s" }
            ),
            None,
        )
        .await
    }
}
