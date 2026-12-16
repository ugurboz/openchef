//! A council task's planning (D-101): every CLI with quota writes its own plan, each
//! member ranks all plans in one anonymous round, a Borda count picks the task's plan
//! and every plan is kept for Chef, who may merge the best parts before approval.

use openchef_core::{Attempt, AttemptRole, AttemptStatus};
use openchef_store::{CouncilPlan, NewAttempt};

use crate::ballot::{self, Ballot};
use crate::engine::{Error, Run};
use crate::events::EventKind;
use crate::plan::{self, Plan};
use crate::reviewing::Judge;
use crate::router::{Agent, Avoid};
use crate::session::Live;

/// The most members a council seats: one per CLI.
const MEMBERS: usize = 4;

/// One seat of the council.
struct Member {
    agent: Agent,
    attempt: Attempt,
    live: Option<Live>,
    plan: Option<Plan>,
    ballot: Option<Ballot>,
}

impl Run<'_> {
    /// Plans the task by council. `Ok(false)` when fewer than two CLIs can plan now or
    /// no member wrote a valid plan: the task is then planned by one planner as usual.
    pub(crate) async fn convene(&mut self) -> Result<bool, Error> {
        let agents = self.seat();
        if agents.len() < 2 {
            self.notice(
                0,
                None,
                "council: only one CLI can plan now; one planner plans",
            );
            return Ok(false);
        }
        let names: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
        self.notice(
            0,
            None,
            format!("council of {}: {}", agents.len(), names.join(", ")),
        );
        let mut members = Vec::new();
        for (n, agent) in agents.into_iter().enumerate() {
            if let Some(m) = self.open_member(agent, n == 0).await? {
                members.push(m);
            }
        }
        self.member_plans(&mut members).await?;
        let mut dropped = Vec::new();
        members.retain_mut(|m| {
            let keep = m.plan.is_some();
            if !keep {
                dropped.push((m.attempt.clone(), m.agent.clone(), m.live.take()));
            }
            keep
        });
        for (a, agent, live) in dropped {
            self.end_member(a, &agent, live, AttemptStatus::Failed, "no valid plan")
                .await?;
        }
        if members.is_empty() {
            self.notice(
                0,
                None,
                "council: no member wrote a valid plan; one planner plans",
            );
            return Ok(false);
        }
        if members.len() > 1 {
            self.debate_round(&mut members).await?;
        }
        self.pick(members).await?;
        Ok(true)
    }

    /// The council's agents: the planner as routed (Chef's model applies), then one of
    /// every other CLI that quota admits.
    fn seat(&self) -> Vec<Agent> {
        let step = self.planning_step();
        let router = &self.e.cfg.router;
        let Ok(first) = router.route(&self.task, &step, &[]) else {
            return Vec::new();
        };
        let mut avoid = Avoid::runtimes([first.runtime.as_str()]);
        let mut seated = vec![first];
        while seated.len() < MEMBERS {
            let Ok(a) = router.route_independent(&self.task, &step, &avoid) else {
                break;
            };
            avoid.runtimes.push(a.runtime.clone());
            seated.push(a);
        }
        seated
    }

    /// Records a member's attempt and opens its session; `None` (recorded) when it
    /// cannot start. The first member is the task's planner.
    async fn open_member(&self, agent: Agent, planner: bool) -> Result<Option<Member>, Error> {
        let attempt = self
            .store()
            .start_attempt(NewAttempt {
                task_id: self.task.id.clone(),
                step_index: 0,
                role: if planner {
                    AttemptRole::Plan
                } else {
                    AttemptRole::Council
                },
                agent: agent.name.clone(),
                runtime: agent.runtime.clone(),
                model: agent.model.clone().unwrap_or_default(),
                pool: agent.pool.clone(),
            })
            .await?;
        let mut ev = self.event(EventKind::AttemptStarted);
        ev.step = Some(0);
        ev.attempt = Some(attempt.id);
        ev.agent = Some(agent.name.clone());
        ev.message = Some(runs(&agent));
        self.publish(ev);
        match self.open_session(&attempt, &agent, None, None, 1).await {
            Ok(l) => Ok(Some(Member {
                agent,
                attempt,
                live: Some(l),
                plan: None,
                ballot: None,
            })),
            Err(e) if e.stopped() || self.shutdown.is_cancelled() => Err(e),
            Err(e) => {
                let why = format!("council member {} could not start: {e}", agent.name);
                self.end_member(attempt, &agent, None, AttemptStatus::Failed, &why)
                    .await?;
                self.notice(0, None, why);
                Ok(None)
            }
        }
    }

    /// Each member's own plan, written without seeing the others: a plan turn and one
    /// repair turn. These are planning, not debate: they spend no debate turn.
    async fn member_plans(&self, members: &mut [Member]) -> Result<(), Error> {
        let judge = Judge {
            what: "plan",
            schema: plan::schema(),
            parse: &plan::parse,
            repair: plan::repair_prompt,
            spends: false,
        };
        let prompt = plan::planner_prompt(&self.task.prompt, self.task.verify.as_deref());
        for m in members.iter_mut() {
            match self
                .judge_turns(0, &m.attempt, &m.agent, &prompt, &mut m.live, &judge)
                .await?
            {
                Ok(p) => m.plan = Some(p),
                Err(why) => self.notice(
                    0,
                    Some(m.attempt.id),
                    format!("council member dropped: {why}"),
                ),
            }
        }
        Ok(())
    }

    /// The one debate round: every member ranks every plan, its own marked as its own.
    async fn debate_round(&mut self, members: &mut [Member]) -> Result<(), Error> {
        let plans: Vec<Plan> = members.iter().filter_map(|m| m.plan.clone()).collect();
        // The debate budget is sized by the largest plan (D-040).
        self.debate_steps = plans.iter().map(|p| p.steps.len()).max().unwrap_or(1);
        let count = plans.len();
        let parse = move |s: Option<&serde_json::Value>, t: &str| ballot::parse(s, t, count);
        let judge = Judge {
            what: "ranking",
            schema: ballot::schema(),
            parse: &parse,
            repair: ballot::repair_prompt,
            spends: true,
        };
        for (n, m) in members.iter_mut().enumerate() {
            let mut ev = self.event(EventKind::CouncilStarted);
            ev.step = Some(0);
            ev.attempt = Some(m.attempt.id);
            ev.agent = Some(m.agent.name.clone());
            ev.message = Some("ranking the plans".into());
            self.publish(ev);
            let prompt = ballot::prompt(&self.task.prompt, &plans, n);
            match self
                .judge_turns(0, &m.attempt, &m.agent, &prompt, &mut m.live, &judge)
                .await?
            {
                Ok(b) => m.ballot = Some(b),
                Err(why) => self.notice(0, Some(m.attempt.id), format!("no ranking: {why}")),
            }
        }
        Ok(())
    }

    /// Scores the ballots, keeps every plan for Chef, ends the members and stores the
    /// winner as the task's plan, which then waits for approval.
    async fn pick(&mut self, members: Vec<Member>) -> Result<(), Error> {
        let ballots: Vec<&Ballot> = members.iter().filter_map(|m| m.ballot.as_ref()).collect();
        let scores = ballot::scores(members.len(), &ballots);
        let ranked = ballots.len();
        let won = ballot::winner(&scores);
        let rows = members
            .iter()
            .enumerate()
            .map(|(n, m)| CouncilPlan {
                task_id: self.task.id.clone(),
                label: ballot::letter(n),
                attempt_id: m.attempt.id,
                agent: m.agent.name.clone(),
                runtime: m.agent.runtime.clone(),
                model: m.agent.model.clone().unwrap_or_default(),
                plan: serde_json::to_string(&m.plan).unwrap_or_default(),
                score: scores[n],
                chosen: n == won,
                ranking: m.ballot.as_ref().map(|b| b.ranking.join(",")),
                critique: m.ballot.as_ref().map(|b| b.critique.clone()),
            })
            .collect();
        self.store().record_council(&self.task.id, rows).await?;
        let summary: Vec<String> = members
            .iter()
            .enumerate()
            .map(|(n, m)| format!("{} {} {}", ballot::letter(n), runs(&m.agent), scores[n]))
            .collect();
        let mut winner = None;
        for (n, mut m) in members.into_iter().enumerate() {
            if n == won {
                self.close_quietly(m.live.take(), 0, m.attempt.id).await;
                winner = Some(m);
            } else {
                self.end_member(
                    m.attempt,
                    &m.agent,
                    m.live,
                    AttemptStatus::Succeeded,
                    "council member",
                )
                .await?;
            }
        }
        let Some(Member {
            attempt,
            plan: Some(p),
            ..
        }) = winner
        else {
            return Err(Error::Session("the council's winner has no plan".into()));
        };
        let mut ev = self.event(EventKind::CouncilFinished);
        ev.step = Some(0);
        ev.status = Some("council".into());
        ev.message = Some(format!(
            "plan {} chosen by {} ranking(s); scores: {}",
            ballot::letter(won),
            ranked,
            summary.join(", ")
        ));
        self.publish(ev);
        self.store_plan(&attempt, &p).await
    }

    /// Closes a member's session and ends its attempt with `status`.
    async fn end_member(
        &self,
        a: Attempt,
        agent: &Agent,
        live: Option<Live>,
        status: AttemptStatus,
        why: &str,
    ) -> Result<(), Error> {
        self.close_quietly(live, 0, a.id).await;
        self.store().end_attempt(a.id, status, why).await?;
        self.attempt_ended(0, &a, agent, status, why);
        Ok(())
    }
}

/// What a member runs, as people read it: `runtime · model`.
fn runs(a: &Agent) -> String {
    match a.model.as_deref().filter(|m| !m.is_empty()) {
        Some(m) => format!("{} · {m}", a.runtime),
        None => a.runtime.clone(),
    }
}
