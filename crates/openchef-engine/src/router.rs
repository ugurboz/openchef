//! Choosing the agent for an attempt (§7.3). The daemon routes by quota (D-035);
//! this ordered router is the engine's simple default, used by tests.

use openchef_core::{Effort, Step, Task};
use time::OffsetDateTime;

/// A routed (runtime, model, pool) triple (§4) with its resolved effort.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// The configured name.
    pub name: String,
    /// `claude`, `codex` or `agy`.
    pub runtime: String,
    /// The model; `None` for the runtime's default.
    pub model: Option<String>,
    /// The quota pool.
    pub pool: String,
    /// The effort; `None` leaves the runtime's default.
    pub effort: Option<Effort>,
}

impl Agent {
    /// What runs, as people read it: `runtime · model`, or the runtime with its default
    /// model. A task may run another model than the agent's own (D-097, #528).
    #[must_use]
    pub fn runs(&self) -> String {
        match &self.model {
            Some(m) if !m.is_empty() => format!("{} · {m}", self.runtime),
            Some(_) | None => self.runtime.clone(),
        }
    }
}

/// No agent is eligible for a step right now.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no eligible agent: {reason}")]
pub struct NoAgent {
    /// The earliest time one may become eligible; `None` when nothing changes by itself.
    pub resume_at: Option<OffsetDateTime>,
    /// Why.
    pub reason: String,
    /// Agents that fit exist, but quota (admission or a cooldown) refuses them all.
    pub quota: bool,
    /// One that fits has quota and only has to finish what it does (D-167).
    pub busy: bool,
}

/// Picks the agent for an attempt at a step. `exclude` lists pools that must not be
/// used for this attempt (they ran out of quota on this step).
pub trait Router: Send + Sync {
    /// The agent for this attempt.
    ///
    /// # Errors
    ///
    /// [`NoAgent`] when none is eligible.
    fn route(&self, task: &Task, step: &Step, exclude: &[String]) -> Result<Agent, NoAgent>;

    /// An agent by name, so a resumed attempt gets the agent's current settings.
    fn agent_named(&self, _name: &str) -> Option<Agent> {
        None
    }

    /// The CLIs a plan may name for a step, each with the agents that run on it, for the
    /// planner: "`agy` (gemini)".
    fn clis(&self) -> Vec<String> {
        Vec::new()
    }

    /// Who takes `step` in place of the agent or model Chef chose for `task`, and why:
    /// what [`Router::route`] decides when the pick cannot run now (D-108). `None` when
    /// the pick holds, or nobody can take the step.
    fn stands_in(&self, _task: &Task, _step: &Step) -> Option<(Agent, String)> {
        None
    }

    /// Whether `task`'s step may move to the agent `name` now (a reassignment, D-046):
    /// the task's pin and the agent's pool admission bind it as they bind routing.
    ///
    /// # Errors
    ///
    /// Why it may not: no such agent, another pinned agent, or the pool refused.
    fn admit_named(&self, task: &Task, name: &str) -> Result<Agent, String> {
        if let Some(pin) = task.user_pin().filter(|p| *p != name) {
            return Err(format!("task {} is pinned to {pin}", task.id));
        }
        self.agent_named(name)
            .ok_or_else(|| format!("no agent named {name}"))
    }

    /// The agent for `task`'s step among those of `runtime` (Chef's `reassign` by
    /// runtime, D-069), under the task's pin and the rules [`Router::route`] applies.
    ///
    /// # Errors
    ///
    /// [`NoAgent`] when no agent of `runtime` may take the step now.
    fn route_runtime(&self, task: &Task, _step: &Step, runtime: &str) -> Result<Agent, NoAgent> {
        Err(NoAgent {
            resume_at: None,
            reason: format!("no {runtime} agent can be picked for task {}", task.id),
            quota: false,
            busy: false,
        })
    }

    /// The work of `attempt` is `reviewed` now, so its open session does nothing, or no
    /// longer (D-168).
    fn under_review(&self, _attempt: i64, _reviewed: bool) {}

    /// An agent independent of the work it judges (reviewer, plan critic, arbiter,
    /// §7.5): its runtime is none of `avoid.runtimes` and its pool none of
    /// `avoid.pools`. A task's pin does not apply.
    ///
    /// # Errors
    ///
    /// [`NoAgent`] when no such agent can work now.
    fn route_independent(
        &self,
        _task: &Task,
        _step: &Step,
        avoid: &Avoid,
    ) -> Result<Agent, NoAgent> {
        Err(NoAgent {
            resume_at: None,
            reason: format!("no agent outside {avoid} is configured"),
            quota: false,
            busy: false,
        })
    }

    /// Why the debate this pool pays for should be lowered (§7.5): an `auto` effort pool
    /// in `yellow` or `red`; `None` when it has room.
    fn pressure(&self, _pool: &str) -> Option<String> {
        None
    }
}

/// What an independent agent must not share with the work it judges.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Avoid {
    /// Runtimes (providers) to avoid.
    pub runtimes: Vec<String>,
    /// Quota pools to avoid.
    pub pools: Vec<String>,
}

impl Avoid {
    /// Avoids these runtimes.
    #[must_use]
    pub fn runtimes(runtimes: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            runtimes: runtimes.into_iter().map(Into::into).collect(),
            pools: Vec::new(),
        }
    }

    /// Whether `agent` is independent of what this avoids.
    #[must_use]
    pub fn allows(&self, agent: &Agent) -> bool {
        !self.runtimes.contains(&agent.runtime) && !self.pools.contains(&agent.pool)
    }
}

impl std::fmt::Display for Avoid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        if !self.runtimes.is_empty() {
            parts.push(format!("providers {}", self.runtimes.join(", ")));
        }
        if !self.pools.is_empty() {
            parts.push(format!("pools {}", self.pools.join(", ")));
        }
        if parts.is_empty() {
            return f.write_str("nothing");
        }
        f.write_str(&parts.join(" and "))
    }
}

/// Reports until when a pool is unusable (quota reset); `None` means usable.
pub type Cooldown = std::sync::Arc<dyn Fn(&str) -> Option<OffsetDateTime> + Send + Sync>;

/// Routes to the first agent whose pool is neither excluded nor cooling down, or to the
/// task's pinned agent.
pub struct Ordered {
    /// In order of preference.
    pub agents: Vec<Agent>,
    /// Pool cooldowns.
    pub cooldown: Option<Cooldown>,
}

impl std::fmt::Debug for Ordered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ordered")
            .field("agents", &self.agents)
            .finish_non_exhaustive()
    }
}

impl Router for Ordered {
    fn route(&self, task: &Task, _step: &Step, exclude: &[String]) -> Result<Agent, NoAgent> {
        let mut earliest: Option<OffsetDateTime> = None;
        // Chef's pick is let go once it cannot run; the user's pin never is.
        let lost = |pin: &&String| {
            let out = |a: &Agent| a.name == **pin && exclude.contains(&a.pool);
            task.chef_pick && self.agents.iter().any(out)
        };
        let pinned = task.agent_pin.as_ref().filter(|pin| !lost(pin));
        for a in &self.agents {
            if pinned.is_some_and(|pin| *pin != a.name) || exclude.contains(&a.pool) {
                continue;
            }
            if let Some(until) = self.cooldown.as_ref().and_then(|c| c(&a.pool)) {
                earliest = Some(earliest.map_or(until, |e| e.min(until)));
                continue;
            }
            return Ok(a.clone());
        }
        let reason = match pinned {
            Some(pin) => format!("pinned agent {pin:?} is unavailable"),
            None => "every configured agent's pool is exhausted".to_owned(),
        };
        Err(NoAgent {
            resume_at: earliest,
            quota: earliest.is_some(),
            busy: false,
            reason,
        })
    }

    fn agent_named(&self, name: &str) -> Option<Agent> {
        self.agents.iter().find(|a| a.name == name).cloned()
    }

    fn route_runtime(&self, task: &Task, step: &Step, runtime: &str) -> Result<Agent, NoAgent> {
        let only = Self {
            agents: self
                .agents
                .iter()
                .filter(|a| a.runtime == runtime)
                .cloned()
                .collect(),
            cooldown: self.cooldown.clone(),
        };
        if only.agents.is_empty() {
            return Err(NoAgent {
                resume_at: None,
                reason: format!("no {runtime} agent is configured"),
                quota: false,
                busy: false,
            });
        }
        only.route(task, step, &[]).map_err(|e| NoAgent {
            reason: format!("no {runtime} agent: {}", e.reason),
            ..e
        })
    }

    fn route_independent(
        &self,
        _task: &Task,
        _step: &Step,
        avoid: &Avoid,
    ) -> Result<Agent, NoAgent> {
        let mut cooling: Option<OffsetDateTime> = None;
        for a in self.agents.iter().filter(|a| avoid.allows(a)) {
            match self.cooldown.as_ref().and_then(|c| c(&a.pool)) {
                None => return Ok(a.clone()),
                Some(until) => cooling = Some(cooling.map_or(until, |e| e.min(until))),
            }
        }
        Err(NoAgent {
            resume_at: cooling,
            reason: match cooling {
                Some(_) => format!("every agent outside {avoid} is out of quota"),
                None => format!("no agent outside {avoid} is available"),
            },
            quota: cooling.is_some(),
            busy: false,
        })
    }
}
