//! Routing by quota (§7.3, §7.4, §10.3; D-026), ported from Go `internal/app/router.go`:
//! each configured agent becomes a candidate with its pool's health, headroom and
//! reset; admission excludes pools that cannot take the step; the implement phase's
//! strategy picks; the effort is resolved for the chosen pool.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openchef_config::{Billing, Config, Phase, Strategy};
use openchef_core::memory::classify_work;
use openchef_core::{Importance, Mode, Step, Task, TaskId};
use openchef_engine::{Agent, Avoid, NoAgent, Router};
use openchef_quota::{Admission, Health, admit, headroom};
use openchef_router::{Candidate, Counters, EffortInput, Request, choose, resolve_effort};
use time::OffsetDateTime;

use crate::app::agents;
use crate::memory::Tracks;
use crate::quota::{Quota, View};

/// Green headroom of at least 40 % that resets within this long would go unused, so
/// auto effort may rise (§7.4).
const SURPLUS_WINDOW: Duration = Duration::from_hours(1);
/// The headroom share that counts as surplus.
const SURPLUS_SHARE: f64 = 0.4;

/// Where the router reads quota from: the monitor, or a fixed view in tests.
pub(crate) trait QuotaSource: Send + Sync {
    /// The current view.
    fn view(&self) -> Arc<View>;
    /// Now.
    fn now(&self) -> OffsetDateTime;
}

impl QuotaSource for Quota {
    fn view(&self) -> Arc<View> {
        Quota::view(self)
    }

    fn now(&self) -> OffsetDateTime {
        Quota::now(self)
    }
}

/// The engine's router once quota is tracked.
pub(crate) struct QuotaRouter {
    /// The configuration in force; `config/reload` replaces it (D-071). A small leaf
    /// value (a pointer), cloned out and never held across `.await` (D-030).
    cfg: Mutex<Arc<Config>>,
    /// Config order.
    agents: Vec<Agent>,
    quota: Arc<dyn QuotaSource>,
    /// Weighted shares, kept for the daemon's life. A small leaf value, never held
    /// across `.await` (D-030).
    counters: Mutex<Counters>,
    /// The review phase's weighted shares, kept apart from the implement phase's.
    review_counters: Mutex<Counters>,
    /// The user's `/model` pins (`[models]`); `settings/set` replaces them. A small leaf
    /// value, cloned out and never held across `.await` (D-030).
    models: Mutex<openchef_config::Models>,
    /// The pool Chef works on now, whose last `[chef] reserve` workers may not use
    /// (D-046). A small leaf value, never held across `.await` (D-030).
    chef_pool: Mutex<Option<String>>,
    /// The runtime the user chose for Chef (`chef/set`, the quick panel's Chef row),
    /// for the daemon's life; `None` lets the router choose. A small leaf value, never
    /// held across `.await` (D-030).
    chef_runtime: Mutex<Option<String>>,
    /// Running attempts, for `max_concurrent` (D-064). A small leaf value, never held
    /// across `.await` (D-030).
    running: Mutex<HashMap<i64, Running>>,
    /// `cursor-agent` is Cursor CLI here, which never asks before it edits (D-107).
    cursor_cli: bool,
    /// The turns the CLIs' accounts refused, and each agent's CLI.
    failures: crate::clis::Failures,
    cli_of: std::collections::BTreeMap<String, String>,
    /// How the agents did so far (#334). A small leaf value, never held across `.await`
    /// (D-030).
    tracks: Mutex<Arc<Tracks>>,
}

/// How long a step waits before routing again when every pool it may use is full.
const FULL_RETRY: time::Duration = time::Duration::seconds(30);
/// How hard Chef thinks unless `/model` pins it.
const CHEF_EFFORT: openchef_core::Effort = openchef_core::Effort::High;

impl std::fmt::Debug for QuotaRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuotaRouter")
            .field("agents", &self.agents)
            .finish_non_exhaustive()
    }
}

/// An agent the router looked at and could not use.
struct Refusal {
    reason: String,
    reset: Option<OffsetDateTime>,
}

/// A running attempt.
struct Running {
    task: TaskId,
    pool: String,
    /// Its work is being reviewed: the session is open and does nothing.
    idle: bool,
}

/// What an agent is wanted for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Seat {
    /// A step of a task.
    Work,
    /// A review of one: sessions that do nothing take no place there, Chef's (D-167) and
    /// those whose own work is being reviewed (D-168).
    Judge,
    /// Chef itself, which may use the reserve kept for it and is never refused for
    /// capacity: it must always be able to work (D-062).
    Chef,
}

/// How [`QuotaRouter::chef`] ranks: a model the user chose for Chef, then the tier.
type ChefRank = (bool, openchef_core::Tier);

impl QuotaRouter {
    pub(crate) fn new(cfg: &Config, quota: Arc<dyn QuotaSource>) -> Self {
        Self {
            agents: agents(cfg),
            cfg: Mutex::new(Arc::new(cfg.clone())),
            quota,
            counters: Mutex::new(Counters::new()),
            review_counters: Mutex::new(Counters::new()),
            models: Mutex::new(cfg.models.clone()),
            chef_pool: Mutex::new(None),
            chef_runtime: Mutex::new(None),
            running: Mutex::new(HashMap::new()),
            cursor_cli: false,
            failures: crate::clis::Failures::default(),
            cli_of: crate::clis::cli_of(cfg),
            tracks: Mutex::default(),
        }
    }

    /// The agents' track record as last read from the store.
    pub(crate) fn tracks(&self) -> Arc<Tracks> {
        Arc::clone(&self.tracks.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Names the agent whose model did the work: a model that Chef chose runs under the
    /// name of any agent of its CLI (D-097), which would take the credit or the blame.
    pub(crate) fn credit(&self, done: &mut openchef_store::FinishedAttempt) {
        let its_model =
            |a: &&Agent| a.runtime == done.runtime && a.model.is_some() && a.model == done.model;
        let mut agents = self.agents.iter().filter(its_model);
        if agents.clone().any(|a| a.name == done.agent) {
            return;
        }
        if let Some(a) = agents.next() {
            done.agent.clone_from(&a.name);
        }
    }

    /// Replaces the agents' track record.
    pub(crate) fn set_tracks(&self, tracks: Tracks) {
        *self.tracks.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(tracks);
    }

    /// The same router, which passes over the agents `failures` speaks of.
    pub(crate) fn with_failures(mut self, failures: crate::clis::Failures) -> Self {
        self.failures = failures;
        self
    }

    /// The same router where `cursor-agent` is Cursor CLI or not. It is told what is
    /// installed, not what the configuration says: that may be older (D-107).
    pub(crate) fn with_cursor_cli(mut self, cursor_cli: bool) -> Self {
        self.cursor_cli = cursor_cli;
        self
    }

    /// Counts `attempt` of `task` on `agent`'s pool until it or its task ends (D-064).
    pub(crate) fn attempt_started(&self, task: &TaskId, attempt: i64, agent: &str) {
        if let Some(a) = self.agents.iter().find(|a| a.name == agent) {
            drop(
                self.running
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(
                        attempt,
                        Running {
                            task: task.clone(),
                            pool: a.pool.clone(),
                            idle: false,
                        },
                    ),
            );
        }
    }

    /// `task` ended: every slot it held is free, also one whose `attempt_ended` never
    /// came (#245), so a lost event cannot block a pool until the daemon restarts.
    pub(crate) fn task_ended(&self, task: &TaskId) {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|_, r| r.task != *task);
    }

    /// `attempt` ended: its slot is free.
    pub(crate) fn attempt_ended(&self, attempt: i64) {
        drop(
            self.running
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&attempt),
        );
    }

    /// Sessions on `pool` now: running attempts, and Chef's when it works there. In a
    /// pool of one Chef's does not count: no worker could ever start there (D-164).
    pub(crate) fn busy(&self, pool: &str) -> u32 {
        let chef = self
            .chef_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_deref()
            == Some(pool)
            && self.capacity(pool) > 1;
        self.attempts_on(pool, |_| true)
            .saturating_add(u32::from(chef))
    }

    /// The running attempts on `pool` that `counts`.
    fn attempts_on(&self, pool: &str, counts: impl Fn(&Running) -> bool) -> u32 {
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let here = running
            .values()
            .filter(|r| r.pool == pool && counts(r))
            .count();
        u32::try_from(here).unwrap_or(u32::MAX)
    }

    /// Whether what is left of `pool`, as `state` says, is kept for Chef.
    fn reserved(&self, pool: &str, state: &openchef_quota::State, now: OffsetDateTime) -> bool {
        let chef = self
            .chef_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !state.windows.is_empty()
            && chef.as_deref() == Some(pool)
            && headroom(state, now).0 <= self.config().chef.reserve
    }

    /// How much a worker on `pool` counts against the others now (D-065): 1 off Chef's
    /// pool or above `[chef] spare_below`, falling in proportion to 0 at the reserve.
    pub(crate) fn spare_factor(&self, pool: &str) -> f64 {
        let chefs = self
            .chef_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_deref()
            == Some(pool);
        let cfg = self.config();
        let (spare, reserve) = (cfg.chef.spare_below, cfg.chef.reserve);
        if !chefs || spare <= reserve {
            return 1.0;
        }
        let free = self.room(pool).1;
        ((free - reserve) / (spare - reserve)).clamp(0.0, 1.0)
    }

    /// `pool`'s `max_concurrent`.
    pub(crate) fn capacity(&self, pool: &str) -> u32 {
        self.config()
            .pools
            .get(pool)
            .map_or(openchef_config::DEFAULT_MAX_CONCURRENT, |p| {
                p.max_concurrent
            })
    }

    /// Records the pool Chef works on, so workers leave its reserve alone (D-046).
    pub(crate) fn set_chef_pool(&self, pool: Option<String>) {
        *self
            .chef_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = pool;
    }

    /// The share of `pool` kept for Chef, when Chef works on it (R7.C1b, #145).
    pub(crate) fn chef_reserve(&self, pool: &str) -> Option<f64> {
        let chef = self
            .chef_pool
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        (chef.as_deref() == Some(pool)).then_some(self.config().chef.reserve)
    }

    /// Whether the user turned `cli` (a runtime, or an ACP agent's id) off (D-131).
    pub(crate) fn turned_off(&self, cli: &str) -> bool {
        self.config().clis_off.contains(cli)
    }

    /// Whether every agent on `pool` runs on a CLI the user turned off.
    pub(crate) fn pool_off(&self, pool: &str) -> bool {
        let mut on_pool = self.agents.iter().filter(|a| a.pool == pool).peekable();
        on_pool.peek().is_some() && on_pool.all(|a| self.turned_off(&a.runtime))
    }

    /// How much room Chef's `pool` has left: its health and the tightest window's free
    /// share (1 when nothing is known).
    pub(crate) fn room(&self, pool: &str) -> (Health, f64) {
        let view = self.quota.view();
        let now = self.quota.now();
        let state = view.state(pool, now);
        let (health, _) = view.health(pool, now);
        let free = if state.windows.is_empty() {
            1.0
        } else {
            headroom(&state, now).0
        };
        (health, free)
    }

    /// The configuration in force.
    pub(crate) fn config(&self) -> Arc<Config> {
        Arc::clone(&self.cfg.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Replaces the configuration in force (`config/reload`): the next routing decision
    /// uses it; running attempts keep their slots.
    pub(crate) fn set_config(&self, cfg: Config) {
        *self.cfg.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(cfg);
    }

    /// The pins in force.
    pub(crate) fn models(&self) -> openchef_config::Models {
        self.models
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the pins for the daemon's life (`settings/set`).
    pub(crate) fn set_models(&self, models: openchef_config::Models) {
        *self.models.lock().unwrap_or_else(PoisonError::into_inner) = models;
    }

    /// `a` decides its own edits and commands, so it runs only confined and is never
    /// Chef (#538, D-102; Cursor CLI, D-107).
    fn confined_only(&self, a: &Agent) -> bool {
        if self.cursor_cli && a.runtime == openchef_runtime::cursor::NAME {
            return true;
        }
        self.config()
            .agents
            .get(&a.name)
            .and_then(|c| c.acp.as_ref())
            .is_some_and(|acp| acp.confined_only)
    }

    /// The `/model` column agent `a`'s pool runs in now.
    fn column(
        &self,
        a: &Agent,
        models: &openchef_config::Models,
    ) -> Option<openchef_config::Column> {
        let cfg = self.config();
        let pool = cfg.pools.get(&a.pool)?;
        Some(openchef_config::column(
            models.profile.unwrap_or(pool.effort_profile),
            pool.plan_tier,
        ))
    }

    /// Whether agent `a` belongs to the `/model` row `target`.
    fn of_row(&self, a: &Agent, target: openchef_config::Target) -> bool {
        use openchef_config::{Runtime, Target};
        match target {
            Target::Chef => !self.confined_only(a),
            // An ACP agent runs under its registry id (`qwen-code`).
            Target::Runtime(r) => {
                a.runtime == r.as_str()
                    || (r == Runtime::Acp
                        && self
                            .config()
                            .agents
                            .get(&a.name)
                            .is_some_and(|c| c.runtime == r))
            }
        }
    }

    /// The column each `/model` row runs in now; empty for a row without an agent.
    // shortcut: a CLI with pools on different plans shows its first agent's column, mark
    // each cell when somebody configures that.
    pub(crate) fn active_columns(
        &self,
        models: &openchef_config::Models,
        targets: &[openchef_config::Target],
    ) -> Vec<String> {
        targets
            .iter()
            .map(|t| {
                let chef = (*t == openchef_config::Target::Chef)
                    .then(|| self.chef().ok())
                    .flatten();
                chef.as_ref()
                    .or_else(|| self.agents.iter().find(|a| self.of_row(a, *t)))
                    .and_then(|a| self.column(a, models))
                    .map_or_else(String::new, |c| c.to_string())
            })
            .collect()
    }

    /// The models the user pinned with `/model` for the CLIs on `pool`, as
    /// `runtime: model` (D-097): Chef sees them, and they win over its choice.
    pub(crate) fn user_pins(&self, pool: &str) -> Vec<String> {
        let models = self.models();
        let mut out: Vec<String> = self
            .agents
            .iter()
            .filter(|a| a.pool == pool)
            .filter_map(|a| {
                Some(format!(
                    "{}: {}",
                    a.runtime,
                    self.pin_of(a, &models)?.model?
                ))
            })
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// The pin of agent `a`'s cell, if any.
    fn pin_of(&self, a: &Agent, models: &openchef_config::Models) -> Option<openchef_config::Pin> {
        let column = self.column(a, models)?;
        let row = |r| {
            models
                .pin(column, openchef_config::Target::Runtime(r))
                .cloned()
        };
        if let Ok(runtime) = a.runtime.parse() {
            return row(runtime);
        }
        // An ACP agent runs under its registry id. The row is every ACP agent's, and a
        // model is one agent's own: it binds only the agent that names it.
        let cfg = self.config();
        let own = cfg.agents.get(&a.name)?;
        (own.runtime == openchef_config::Runtime::Acp).then_some(())?;
        row(own.runtime).map(|p| openchef_config::Pin {
            model: p.model.filter(|m| a.model.as_ref() == Some(m)),
            ..p
        })
    }

    /// Chef's agent now (D-046): the strongest admitted agent its `/model` pin allows
    /// (frontier first, in configured order), at the pinned effort or `high`.
    ///
    /// # Errors
    ///
    /// [`NoAgent`] when no agent may work now.
    pub(crate) fn chef(&self) -> Result<Agent, NoAgent> {
        let chosen = self.chef_runtime();
        match chosen.as_deref().map(|r| self.chef_among(Some(r))) {
            Some(Ok(agent)) => Ok(agent),
            // The chosen runtime cannot be Chef now: the router's pick until it can.
            Some(Err(_)) | None => self.chef_among(None),
        }
    }

    /// The runtime the user chose for Chef; `None` when the router chooses.
    pub(crate) fn chef_runtime(&self) -> Option<String> {
        self.chef_runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Chef runs on `runtime` from its next move on; `None` gives the choice back to
    /// the router.
    ///
    /// # Errors
    ///
    /// A runtime no configured agent uses.
    pub(crate) fn set_chef_runtime(&self, runtime: Option<String>) -> Result<(), String> {
        if let Some(r) = &runtime
            && !self
                .agents
                .iter()
                .any(|a| &a.runtime == r && !self.confined_only(a))
        {
            return Err(format!("no configured agent that can be Chef runs on {r}"));
        }
        *self
            .chef_runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = runtime;
        Ok(())
    }

    /// Each runtime Chef may run on, in configured order, with its pool's quota, so the
    /// quick panel can mark one out of quota (#383). A runtime that cannot be Chef now
    /// says when it is back.
    pub(crate) fn chef_runtimes(&self) -> Vec<openchef_api::ChefRuntimeWire> {
        let mut out: Vec<openchef_api::ChefRuntimeWire> = Vec::new();
        for a in &self.agents {
            if self.confined_only(a) || out.iter().any(|c| c.runtime == a.runtime) {
                continue;
            }
            let pick = self.chef_among(Some(&a.runtime));
            let pool = pick
                .as_ref()
                .map_or_else(|_| a.pool.clone(), |p| p.pool.clone());
            let (health, free) = self.room(&pool);
            out.push(openchef_api::ChefRuntimeWire {
                runtime: a.runtime.clone(),
                pool,
                health: health.as_str().to_owned(),
                used: (health != Health::Unknown).then(|| crate::settings::percent_u8(1.0 - free)),
                ready: pick.is_ok(),
                back_at: pick.err().and_then(|e| e.resume_at),
            });
        }
        out
    }

    /// [`Self::chef`] among the agents of `runtime`, or all of them.
    fn chef_among(&self, runtime: Option<&str>) -> Result<Agent, NoAgent> {
        let models = self.models();
        let view = self.quota.view();
        let now = self.quota.now();
        let mut refused = Vec::new();
        // The model the user chose for Chef first, whatever its tier: another CLI's pool may
        // run in a column without that pin.
        let mut best: Option<(ChefRank, Agent, Option<openchef_config::Pin>)> = None;
        for a in &self.agents {
            if runtime.is_some_and(|r| a.runtime != r) || self.confined_only(a) {
                continue;
            }
            let pin = self
                .column(a, &models)
                .and_then(|c| models.pin(c, openchef_config::Target::Chef))
                .cloned();
            if pin
                .as_ref()
                .and_then(|p| p.model.as_deref())
                .is_some_and(|m| a.model.as_deref() != Some(m))
            {
                continue;
            }
            let (c, r) = self.candidate(a, &view, now, &[], Seat::Chef);
            refused.extend(r);
            let rank = (pin.as_ref().is_some_and(|p| p.model.is_some()), c.tier);
            if c.excluded || best.as_ref().is_some_and(|(b, _, _)| *b >= rank) {
                continue;
            }
            best = Some((rank, a.clone(), pin));
        }
        let Some((_, a, pin)) = best else {
            if self.agents.iter().all(|a| self.confined_only(a)) {
                return Err(no_agent(NEVER_CHEF.into(), &[], false));
            }
            return Err(no_agent("no agent can be Chef now".into(), &refused, true));
        };
        Ok(Agent {
            effort: Some(pin.and_then(|p| p.effort).unwrap_or(CHEF_EFFORT)),
            ..a
        })
    }

    /// Who takes over as Chef (R7.O3, D-062): not an agent of `leaving_pool`, standard
    /// tier or better, admitted now; `preferred` (the nominated successor) when it
    /// qualifies, else the one with the most quota left. The effort is the `/model`
    /// pin or `high`, as for [`Self::chef`].
    ///
    /// # Errors
    ///
    /// [`NoAgent`] when no agent qualifies; `resume_at` is the first reset.
    pub(crate) fn chef_successor(
        &self,
        leaving_pool: &str,
        preferred: Option<&str>,
    ) -> Result<Agent, NoAgent> {
        let models = self.models();
        let view = self.quota.view();
        let now = self.quota.now();
        let exclude = [leaving_pool.to_owned()];
        let mut refused = Vec::new();
        let mut best: Option<(bool, f64, Agent, Option<openchef_config::Pin>)> = None;
        for a in &self.agents {
            if a.pool == leaving_pool || self.confined_only(a) {
                continue;
            }
            let pin = self
                .column(a, &models)
                .and_then(|c| models.pin(c, openchef_config::Target::Chef))
                .cloned();
            let (c, r) = self.candidate(a, &view, now, &exclude, Seat::Chef);
            refused.extend(r);
            if c.excluded || c.tier < openchef_core::Tier::Standard {
                continue;
            }
            let named = preferred == Some(a.name.as_str());
            let free = self.room(&a.pool).1;
            let better = best
                .as_ref()
                .is_none_or(|(n, f, _, _)| (named, free) > (*n, *f));
            if better {
                best = Some((named, free, a.clone(), pin));
            }
        }
        let Some((_, _, a, pin)) = best else {
            return Err(no_agent(
                "no other agent can be Chef now".into(),
                &refused,
                true,
            ));
        };
        Ok(Agent {
            effort: Some(pin.and_then(|p| p.effort).unwrap_or(CHEF_EFFORT)),
            ..a
        })
    }

    /// The next cheaper model for Chef on `current`'s pool (D-063): the strongest
    /// admitted agent there of a lower tier than `current`, at `current`'s effort.
    pub(crate) fn chef_cheaper(&self, current: &Agent) -> Option<Agent> {
        let view = self.quota.view();
        let now = self.quota.now();
        let tier_of = |a: &Agent| self.candidate(a, &view, now, &[], Seat::Chef).0;
        let own = self.agents.iter().find(|a| a.name == current.name)?;
        let ceiling = tier_of(own).tier;
        let mut best: Option<(openchef_core::Tier, &Agent)> = None;
        for a in self
            .agents
            .iter()
            .filter(|a| a.pool == current.pool && a.name != current.name && !self.confined_only(a))
        {
            let c = tier_of(a);
            if c.excluded || c.tier >= ceiling || best.is_some_and(|(t, _)| t >= c.tier) {
                continue;
            }
            best = Some((c.tier, a));
        }
        best.map(|(_, a)| Agent {
            effort: current.effort,
            ..a.clone()
        })
    }

    /// What every cell of the matrix resolves to now, without quota: for a runtime the
    /// first configured agent of it a normal step may use (a pinned model narrows it,
    /// and any tier runs it, D-097),
    /// for Chef the first frontier agent; the effort is the pin, the agent's own, or
    /// §7.4's for that column's profile, for Chef the pin or [`CHEF_EFFORT`].
    pub(crate) fn preview(
        &self,
        models: &openchef_config::Models,
        targets: &[openchef_config::Target],
    ) -> Vec<openchef_api::PreviewWire> {
        use openchef_config::{Column, Target};
        let mut out = Vec::new();
        for column in Column::ALL {
            let profile = match column {
                Column::Economy => openchef_config::EffortProfile::Economy,
                Column::Balanced => openchef_config::EffortProfile::Balanced,
                Column::Quality => openchef_config::EffortProfile::Quality,
            };
            for target in targets {
                let pin = models.pin(*column, *target);
                let importance = if *target == Target::Chef {
                    Importance::High
                } else {
                    Importance::Normal
                };
                let allowed = openchef_router::allowed_tiers(importance);
                let chosen = self.agents.iter().find(|a| {
                    let of_row = self.of_row(a, *target);
                    // A runtime's agent with no model takes its row's pin (#563).
                    let model_ok = pin.and_then(|p| p.model.as_deref()).is_none_or(|m| {
                        a.model.as_deref() == Some(m)
                            || (a.model.is_none() && *target != Target::Chef)
                    });
                    // D-097: a model pin is the user's consent to that model on any
                    // work, whatever its agent's tier; Chef's too, as `chef_among` starts it.
                    let consented = pin.and_then(|p| p.model.as_deref()).is_some();
                    let tier_ok = consented
                        || self
                            .config()
                            .agents
                            .get(&a.name)
                            .is_some_and(|c| allowed.contains(&c.tier));
                    of_row && model_ok && tier_ok
                });
                let Some(a) = chosen else {
                    out.push(openchef_api::PreviewWire {
                        column: column.to_string(),
                        target: target.to_string(),
                        model: String::new(),
                        effort: "none eligible".to_owned(),
                    });
                    continue;
                };
                let plan = self.config().pools.get(&a.pool).and_then(|p| p.plan_tier);
                let effort = resolve_effort(EffortInput {
                    importance,
                    profile,
                    plan,
                    health: Health::Green,
                    surplus: false,
                    pin: pin.and_then(|p| p.effort).or(if *target == Target::Chef {
                        Some(CHEF_EFFORT)
                    } else {
                        a.effort
                    }),
                });
                out.push(openchef_api::PreviewWire {
                    column: column.to_string(),
                    target: target.to_string(),
                    model: pin
                        .and_then(|p| p.model.clone())
                        .or_else(|| a.model.clone())
                        .unwrap_or_default(),
                    effort: effort.level.to_string(),
                });
            }
        }
        out
    }

    /// Whether `pool` is paid per use and kept for when the user is at the desk (D-093).
    fn paid_and_kept_home(&self, pool: &str) -> bool {
        self.config()
            .pools
            .get(pool)
            .is_some_and(|p| p.billing == openchef_config::Billing::Api && !p.use_while_away)
    }

    /// Why `a` may not work on `task` while the user is away: its pool is paid per use and
    /// kept for when they are back (D-093).
    fn kept_home(&self, task: &Task, a: &Agent) -> Option<Refusal> {
        (task.unattended && self.paid_and_kept_home(&a.pool)).then(|| Refusal {
            reason: format!(
                "{}: pool {} is paid per use and not used while you are away (use_while_away)",
                a.name, a.pool
            ),
            reset: None,
        })
    }

    /// Whether a model pin rules agent `a` out: its cell pins another model. An agent
    /// with no model runs any model its CLI pins (#563), as it runs Chef's pick (D-092).
    fn pinned_away(&self, a: &Agent, models: &openchef_config::Models) -> bool {
        self.pin_of(a, models)
            .and_then(|p| p.model)
            .is_some_and(|m| a.model.as_deref().is_some_and(|own| own != m))
    }

    fn candidate(
        &self,
        a: &Agent,
        view: &View,
        now: OffsetDateTime,
        exclude: &[String],
        seat: Seat,
    ) -> (Candidate, Option<Refusal>) {
        let state = view.state(&a.pool, now);
        let (health, reset) = view.health(&a.pool, now);
        let reserved = seat != Seat::Chef && self.reserved(&a.pool, &state, now);
        let cap = self.capacity(&a.pool);
        let busy = match seat {
            Seat::Work => self.busy(&a.pool),
            Seat::Judge => self.attempts_on(&a.pool, |r| !r.idle),
            Seat::Chef => 0,
        };
        let full = seat != Seat::Chef && busy >= cap;
        let refusal = if self.turned_off(&a.runtime) {
            Some(TURNED_OFF.to_owned())
        } else if exclude.contains(&a.pool) {
            Some("ran out on this step".to_owned())
        } else if full {
            Some(format!("{} is full ({busy}/{cap} sessions)", a.pool))
        } else if reserved {
            Some("reserved for Chef".to_owned())
        } else {
            match admit(health, &state, view.estimate(&a.pool)) {
                Admission::Admitted => None,
                Admission::Refused { reason } => Some(reason),
            }
        };
        let (free, reset_in) = headroom(&state, now);
        let cfg = self.config();
        let phase = cfg.routing.get(&Phase::Implement);
        let cand = Candidate {
            agent: a.name.clone(),
            pool: a.pool.clone(),
            tier: cfg
                .agents
                .get(&a.name)
                .map_or(openchef_core::Tier::Standard, |c| c.tier),
            health,
            headroom: free,
            reset_in,
            api: cfg
                .pools
                .get(&a.pool)
                .is_some_and(|p| p.billing == Billing::Api),
            excluded: refusal.is_some(),
            weight: phase
                .and_then(|p| p.weights.get(&a.name).copied())
                .unwrap_or(0),
            track: 1.0,
        };
        // A full pool frees a slot when an attempt ends; route again shortly.
        // shortcut: counts come from attempt events, so two steps routed in the same
        // instant may both take the last slot; a per-pool lease would close it.
        // Chef's reserve opens again when the tightest window resets: the task waits
        // for quota then rather than needing the user (live check, 2026-12-13).
        // Only the user turns a CLI on again: no reset to wait for.
        let reset = if self.turned_off(&a.runtime) {
            None
        } else if full {
            Some(now + FULL_RETRY)
        } else if reserved {
            reset.or_else(|| reset_in.map(|d| now + d))
        } else {
            reset
        };
        let refusal = refusal.map(|r| Refusal {
            reason: format!("{}: {r}", a.name),
            reset,
        });
        let mut cand = cand;
        if seat != Seat::Chef {
            // Workers leave Chef's pool gradually before the reserve closes it (D-065).
            cand.headroom *= self.spare_factor(&a.pool);
        }
        (cand, refusal)
    }

    /// The chosen agent's effort for its pool now (§7.4).
    fn effort(&self, a: &Agent, importance: Importance, view: &View, now: OffsetDateTime) -> Agent {
        let cfg = self.config();
        let Some(pool) = cfg.pools.get(&a.pool) else {
            return a.clone();
        };
        let state = view.state(&a.pool, now);
        let (health, _) = view.health(&a.pool, now);
        let (free, reset_in) = headroom(&state, now);
        let surplus = health == Health::Green
            && free >= SURPLUS_SHARE
            && reset_in.is_some_and(|r| !r.is_zero() && r < SURPLUS_WINDOW);
        let models = self.models();
        let pinned = self.pin_of(a, &models).and_then(|p| p.effort);
        let effort = resolve_effort(EffortInput {
            importance,
            profile: models.profile.unwrap_or(pool.effort_profile),
            plan: pool.plan_tier,
            health,
            surplus,
            // The user's `/model` pin first, then the agent's own (§7.4).
            pin: pinned.or(a.effort),
        });
        Agent {
            effort: Some(effort.level),
            ..a.clone()
        }
    }
}

/// Why an agent of a CLI the user turned off gets no work.
pub(crate) const TURNED_OFF: &str = "its CLI is turned off (turn it on in /clis)";

/// Whether quota alone stops these candidates: some exist and none may work now.
fn quota_bound(cands: &[Candidate]) -> bool {
    !cands.is_empty()
        && cands
            .iter()
            .all(|c| c.excluded || c.health == Health::Exhausted)
}

/// Why no agent can be Chef when each one decides its own permissions (D-102, D-107):
/// waiting for quota would not help.
pub(crate) const NEVER_CHEF: &str = "every agent set up here runs only confined, so none can be Chef: install and sign in to Claude Code, Codex or OpenCode, then run `openchef init --force`";

fn no_agent(reason: String, refused: &[Refusal], quota: bool) -> NoAgent {
    let resume_at = refused.iter().filter_map(|r| r.reset).min();
    let reason = if refused.is_empty() {
        reason
    } else {
        let why: Vec<&str> = refused.iter().map(|r| r.reason.as_str()).collect();
        format!("{reason} ({})", why.join("; "))
    };
    NoAgent {
        resume_at,
        reason,
        quota,
        busy: false,
    }
}

/// `task` without the agent and the model Chef chose for it.
fn unpicked(task: &Task) -> Task {
    Task {
        agent_pin: None,
        model_pin: None,
        ..task.clone()
    }
}

impl QuotaRouter {
    /// `task` as `step` sees it: the CLI the plan names for the step stands in the place
    /// of Chef's pick (D-153). The user's own pin wins over it, and a name nobody here
    /// has changes nothing.
    fn for_step<'t>(&self, task: &'t Task, step: &Step) -> std::borrow::Cow<'t, Task> {
        let users = !task.chef_pick && (task.agent_pin.is_some() || task.model_pin.is_some());
        let named = step.cli.as_deref().map(str::trim).filter(|_| !users);
        let runtime = named.and_then(|n| {
            let is = |s: &str| s.eq_ignore_ascii_case(n);
            let a = self.agents.iter();
            a.clone()
                .find(|a| is(&a.runtime))
                .or_else(|| a.clone().find(|a| is(&a.name)))
                .map(|a| a.runtime.as_str())
        });
        let Some(runtime) = runtime else {
            return std::borrow::Cow::Borrowed(task);
        };
        let picked = task.model_pin.as_deref().and_then(|p| p.split_once(':'));
        let model = picked.filter(|(r, _)| *r == runtime).map_or("", |(_, m)| m);
        std::borrow::Cow::Owned(Task {
            agent_pin: None,
            model_pin: Some(format!("{runtime}:{model}")),
            chef_pick: true,
            ..task.clone()
        })
    }

    /// Why the agent `name` cannot take `task`'s work: what the task needs that the
    /// agent does not take in (D-096); `None` when it takes all of it.
    fn lacks(&self, task: &Task, name: &str) -> Option<String> {
        if task.needs.is_empty() {
            return None;
        }
        let has = self
            .config()
            .agents
            .get(name)
            .map_or_default(openchef_config::Agent::capabilities);
        let missing: Vec<&str> = task
            .needs
            .iter()
            .filter(|c| !has.contains(c))
            .map(|c| c.as_str())
            .collect();
        (!missing.is_empty()).then(|| {
            format!(
                "agent {name} does not take in {} (the task needs it)",
                missing.join(", ")
            )
        })
    }

    /// [`Router::route`] among the agents of `runtime` (every agent when `None`).
    fn route_among(
        &self,
        task: &Task,
        step: &Step,
        exclude: &[String],
        runtime: Option<&str>,
        counters: &Mutex<Counters>,
    ) -> Result<Agent, NoAgent> {
        let importance = step.importance.at_least(task.importance);
        let now = self.quota.now();
        let view = self.quota.view();
        let mut cands = Vec::new();
        let mut refused = Vec::new();
        let models = self.models();
        let record = self
            .config()
            .memory
            .enabled
            .then(|| (self.tracks(), classify_work(&step.title, &step.files)));
        // Chef's model keeps the step on its CLI (D-092, #484); the `/model` matrix then
        // picks the agent there.
        let runtime = runtime.or_else(|| {
            task.agent_pin
                .is_none()
                .then(|| task.model_pin.as_deref()?.split_once(':').map(|(r, _)| r))
                .flatten()
        });
        for a in self
            .agents
            .iter()
            .filter(|a| runtime.is_none_or(|r| r == a.runtime))
        {
            if task.agent_pin.as_ref().is_some_and(|pin| *pin != a.name) {
                continue;
            }
            // D-096: only an agent that takes in what the work needs; a pin does not
            // lift it.
            if let Some(why) = self.lacks(task, &a.name) {
                if task.agent_pin.is_some() {
                    return Err(no_agent(format!("pinned {why}"), &refused, false));
                }
                refused.push(Refusal {
                    reason: why,
                    reset: None,
                });
                continue;
            }
            // An explicit agent pin on the task wins over the `/model` matrix.
            if task.agent_pin.is_none() && self.pinned_away(a, &models) {
                continue;
            }
            let (mut c, r) = self.candidate(a, &view, now, exclude, Seat::Work);
            if let Some((tracks, work)) = &record {
                c.track = tracks.factor(&a.name, *work);
            }
            refused.extend(r);
            if !c.excluded
                && let Some(why) = self
                    .kept_home(task, a)
                    .or_else(|| self.refused_pick(task, a, now))
            {
                c.excluded = true;
                refused.push(why);
            }
            cands.push(c);
        }
        let pick = if let Some(pin) = &task.agent_pin {
            // A pin disables selection (§7.3), not admission.
            match cands.first() {
                None => {
                    return Err(no_agent(
                        format!("pinned agent {pin:?} is not configured"),
                        &refused,
                        false,
                    ));
                }
                Some(c) if c.excluded => {
                    return Err(no_agent(
                        format!("pinned agent {pin:?} cannot take the step now"),
                        &refused,
                        true,
                    ));
                }
                Some(c) => c.agent.clone(),
            }
        } else {
            let strategy = models.strategy.unwrap_or_else(|| {
                self.config()
                    .routing
                    .get(&Phase::Implement)
                    .map_or(Strategy::Auto, |p| p.strategy)
            });
            let req = Request {
                strategy,
                importance,
                // D-097: a CLI Chef or the user chose takes any of its agents' tiers.
                any_tier: runtime.is_some(),
            };
            self.choose(req, &cands, counters, |a| {
                self.with_task_model(task, a.clone()).model
            })
            .map_err(|(e, waits, busy)| NoAgent {
                busy,
                ..no_agent(e.to_string(), &refused, waits)
            })?
            .agent
        };
        let Some(a) = self.agents.iter().find(|a| a.name == pick) else {
            return Err(no_agent(
                format!("agent {pick:?} vanished"),
                &refused,
                false,
            ));
        };
        Ok(self.with_task_model(task, self.effort(a, importance, &view, now)))
    }

    /// [`choose`], first among the agents whose account did not just refuse a turn of the
    /// model they would run: it would refuse the next one too, and a review lost its
    /// turn to each. When another only has to finish what it does, it is waited for; when
    /// nobody else can work they are tried again. With the error: whether waiting helps, and
    /// whether it is only for a busy agent.
    fn choose(
        &self,
        req: Request,
        cands: &[Candidate],
        counters: &Mutex<Counters>,
        model: impl Fn(&Agent) -> Option<String>,
    ) -> Result<openchef_router::Decision, (openchef_router::NoCandidate, bool, bool)> {
        let now = self.quota.now();
        let refused = |c: &Candidate| {
            let agent = self.agents.iter().find(|a| a.name == c.agent);
            agent.is_some_and(|a| self.account_refuses(&a.name, model(a).as_deref(), now))
        };
        let working: Vec<Candidate> = cands.iter().filter(|c| !refused(c)).cloned().collect();
        let mut counters = counters.lock().unwrap_or_else(PoisonError::into_inner);
        let no = match choose(req, &working, &mut counters) {
            Ok(done) => return Ok(done),
            Err(no) => no,
        };
        // As if they were done; no round robin moves for the question.
        let soon: Vec<Candidate> = working
            .into_iter()
            .filter(|c| self.only_busy(c))
            .map(|c| Candidate {
                excluded: false,
                ..c
            })
            .collect();
        if choose(req, &soon, &mut Counters::default()).is_ok() {
            return Err((no, true, true));
        }
        choose(req, cands, &mut counters).map_err(|no| (no, quota_bound(cands), false))
    }

    /// Why `a`, Chef's pick for `task`, is passed over: its account just refused the model.
    /// The work goes on elsewhere (D-108); the user's own pick is tried again.
    fn refused_pick(&self, task: &Task, a: &Agent, now: OffsetDateTime) -> Option<Refusal> {
        let picked = task.chef_pick && (task.agent_pin.is_some() || task.model_pin.is_some());
        let model = self.with_task_model(task, a.clone()).model;
        (picked && self.account_refuses(&a.name, model.as_deref(), now)).then(|| Refusal {
            reason: format!("the account of {} just refused its model", a.name),
            reset: None,
        })
    }

    /// Whether the account of `agent`'s CLI refused a turn of `model` shortly before `now`.
    fn account_refuses(&self, agent: &str, model: Option<&str>, now: OffsetDateTime) -> bool {
        let cli = self.cli_of.get(agent);
        cli.is_some_and(|cli| self.failures.refuses(cli, model, now))
    }

    /// Whether `c` cannot work now because its sessions are all taken, which ends soon.
    fn only_busy(&self, c: &Candidate) -> bool {
        let off = self
            .agent_named(&c.agent)
            .is_none_or(|a| self.turned_off(&a.runtime));
        let now = self.quota.now();
        !off && c.health != Health::Exhausted
            && !self.reserved(&c.pool, &self.quota.view().state(&c.pool, now), now)
            && self.busy(&c.pool) >= self.capacity(&c.pool)
    }

    /// D-108: whether Chef's pick for `task`, refused with `no`, is spent or cannot run.
    /// The step goes on elsewhere then, as an unpinned one does, instead of waiting for
    /// the reset; so does a step of a `team` task whose pick is busy, as waiting there
    /// would run its steps one after another (D-150).
    /// A CLI the plan `named` for the step (D-153) is waited for in both modes.
    fn lets_go(&self, task: &Task, named: bool, no: &NoAgent, exclude: &[String]) -> bool {
        let holds = named || task.mode == Mode::Isolated;
        let waits = holds && self.pick_is_busy(task, exclude);
        task.chef_pick && no.quota && !waits
    }

    /// Whether Chef's pick for `task` only waits for a free session, which comes soon
    /// and on the CLI Chef chose.
    fn pick_is_busy(&self, task: &Task, exclude: &[String]) -> bool {
        let runtime = task.model_pin.as_deref().and_then(|p| p.split_once(':'));
        self.agents.iter().any(|a| {
            let picked = match &task.agent_pin {
                Some(pin) => *pin == a.name,
                None => runtime.is_some_and(|(r, _)| r == a.runtime),
            };
            picked
                && !exclude.contains(&a.pool)
                && self.busy(&a.pool) >= self.capacity(&a.pool)
                && self.quota.view().health(&a.pool, self.quota.now()).0 != Health::Exhausted
        })
    }

    /// The model the user pinned with `/model` on `a`'s CLI.
    fn user_model(&self, a: &Agent) -> Option<String> {
        self.pin_of(a, &self.models()).and_then(|p| p.model)
    }

    /// `a` with the model the user pinned with `/model` on its CLI, also when Chef
    /// pinned the agent (D-097, #500); else with the model Chef chose for `task` when
    /// `a` runs on that model's CLI (D-092).
    fn with_task_model(&self, task: &Task, a: Agent) -> Agent {
        if let Some(model) = self.user_model(&a) {
            return Agent {
                model: Some(model),
                ..a
            };
        }
        let Some((runtime, model)) = task.model_pin.as_deref().and_then(|p| p.split_once(':'))
        else {
            return a;
        };
        if a.runtime != runtime || model.is_empty() {
            return a;
        }
        Agent {
            model: Some(model.to_owned()),
            ..a
        }
    }
}

impl Router for QuotaRouter {
    fn route(&self, task: &Task, step: &Step, exclude: &[String]) -> Result<Agent, NoAgent> {
        let task = self.for_step(task, step);
        let named = matches!(task, std::borrow::Cow::Owned(_));
        let no = match self.route_among(&task, step, exclude, None, &self.counters) {
            Err(no) if self.lets_go(&task, named, &no, exclude) => no,
            done => return done,
        };
        self.route_among(&unpicked(&task), step, exclude, None, &self.counters)
            .map_err(|other| NoAgent {
                resume_at: [no.resume_at, other.resume_at].into_iter().flatten().min(),
                ..other
            })
    }

    fn clis(&self) -> Vec<String> {
        let mut clis = std::collections::BTreeMap::<&str, Vec<&str>>::new();
        for a in &self.agents {
            clis.entry(&a.runtime).or_default().push(&a.name);
        }
        clis.iter()
            .map(|(cli, agents)| format!("`{cli}` ({})", agents.join(", ")))
            .collect()
    }

    fn stands_in(&self, task: &Task, step: &Step) -> Option<(Agent, String)> {
        let task = &self.for_step(task, step);
        let named = matches!(task, std::borrow::Cow::Owned(_));
        // Only a question: it takes no turn of a round robin.
        let counters = Mutex::new(Counters::default());
        let no = self
            .route_among(task, step, &[], None, &counters)
            .err()
            .filter(|no| self.lets_go(task, named, no, &[]))?;
        let agent = self.route_among(&unpicked(task), step, &[], None, &counters);
        Some((agent.ok()?, no.reason))
    }

    fn route_runtime(&self, task: &Task, step: &Step, runtime: &str) -> Result<Agent, NoAgent> {
        let pinned = task.user_pin();
        if let Some(pin) =
            pinned.filter(|p| self.agent_named(p).is_some_and(|a| a.runtime != runtime))
        {
            return Err(no_agent(
                format!("no {runtime} agent: task {} is pinned to {pin}", task.id),
                &[],
                false,
            ));
        }
        if !self.agents.iter().any(|a| a.runtime == runtime) {
            return Err(no_agent(
                format!("no {runtime} agent is configured"),
                &[],
                false,
            ));
        }
        let unpinned = Task {
            agent_pin: task.user_pin().map(str::to_owned),
            ..task.clone()
        };
        self.route_among(&unpinned, step, &[], Some(runtime), &self.counters)
            .map_err(|e| NoAgent {
                reason: format!("no {runtime} agent: {}", e.reason),
                ..e
            })
    }

    fn agent_named(&self, name: &str) -> Option<Agent> {
        self.agents.iter().find(|a| a.name == name).cloned()
    }

    fn admit_named(&self, task: &Task, name: &str) -> Result<Agent, String> {
        if let Some(pin) = task.user_pin().filter(|p| *p != name) {
            return Err(format!("task {} is pinned to {pin}", task.id));
        }
        let a = self
            .agent_named(name)
            .ok_or_else(|| format!("no agent named {name}"))?;
        if let Some(why) = self.lacks(task, name) {
            return Err(why);
        }
        let (_, refused) =
            self.candidate(&a, &self.quota.view(), self.quota.now(), &[], Seat::Work);
        match refused.or_else(|| self.kept_home(task, &a)) {
            Some(r) => Err(r.reason),
            None => Ok(self.with_task_model(task, a)),
        }
    }

    fn pressure(&self, pool: &str) -> Option<String> {
        let profile = self.config().pools.get(pool)?.effort_profile;
        if profile != openchef_config::EffortProfile::Auto {
            return None;
        }
        let (health, _) = self.quota.view().health(pool, self.quota.now());
        matches!(health, Health::Yellow | Health::Red).then(|| format!("pool {pool} is {health}"))
    }

    fn under_review(&self, attempt: i64, reviewed: bool) {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(r) = running.get_mut(&attempt) {
            r.idle = reviewed;
        }
    }

    fn route_independent(&self, task: &Task, step: &Step, avoid: &Avoid) -> Result<Agent, NoAgent> {
        let importance = step.importance.at_least(task.importance);
        let now = self.quota.now();
        let view = self.quota.view();
        let mut cands = Vec::new();
        let mut refused = Vec::new();
        let models = self.models();
        for a in self.agents.iter().filter(|a| {
            !avoid.runtimes.contains(&a.runtime)
                && !avoid.pools.contains(&a.pool)
                && !self.pinned_away(a, &models)
        }) {
            let (mut c, r) = self.candidate(a, &view, now, &[], Seat::Judge);
            refused.extend(r);
            if !c.excluded
                && let Some(home) = self.kept_home(task, a)
            {
                c.excluded = true;
                refused.push(home);
            }
            cands.push(c);
        }
        let strategy = self
            .config()
            .routing
            .get(&Phase::Review)
            .map_or(Strategy::Auto, |p| p.strategy);
        let req = Request {
            strategy,
            importance,
            any_tier: false,
        };
        let model = |a: &Agent| self.user_model(a).or_else(|| a.model.clone());
        let pick = self
            .choose(req, &cands, &self.review_counters, model)
            .map_err(|(e, waits, busy)| NoAgent {
                busy,
                ..no_agent(format!("no agent outside {avoid}: {e}"), &refused, waits)
            })?
            .agent;
        let Some(a) = self.agents.iter().find(|a| a.name == pick) else {
            return Err(no_agent(
                format!("agent {pick:?} vanished"),
                &refused,
                false,
            ));
        };
        // The user's own `/model` pin holds for reviewers too; Chef's pick for the task
        // is about the work, not its review.
        let a = self.effort(a, importance, &view, now);
        let model = model(&a);
        Ok(Agent { model, ..a })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use openchef_config::{
        Agent as AgentConfig, Billing, Config, EffortProfile, Phase, PhaseRouting, PlanTier, Pool,
        Provider, Quota as QuotaSwitches, Runtime, Strategy,
    };
    use openchef_core::{Effort, Importance, Step, StepStatus, TaskId, Tier};
    use openchef_engine::Router as _;
    use openchef_quota::{Observation, Source, Window};
    use time::OffsetDateTime;
    use time::macros::datetime;

    use super::{QuotaRouter, QuotaSource};
    use crate::quota::View;

    const NOW: OffsetDateTime = datetime!(2026-11-26 12:00 UTC);

    /// Fixed pool states and estimates, replaceable between routings.
    #[derive(Default)]
    struct FakeQuota {
        used: Mutex<BTreeMap<String, (f64, Duration)>>,
        estimates: Mutex<BTreeMap<String, Vec<f64>>>,
    }

    impl FakeQuota {
        fn set(&self, pool: &str, used: f64, reset: Duration) {
            let _old = self
                .used
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(pool.into(), (used, reset));
        }

        /// An estimate of `e`: three equal step costs.
        fn estimate(&self, pool: &str, e: f64) {
            let _old = self
                .estimates
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(pool.into(), vec![e; 3]);
        }
    }

    impl QuotaSource for FakeQuota {
        fn view(&self) -> Arc<View> {
            let used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
            let obs: Vec<Observation> = used
                .iter()
                .map(|(pool, (u, reset))| Observation {
                    pool: pool.clone(),
                    source: Source::Stream,
                    at: NOW,
                    windows: vec![Window {
                        name: "five_hour".into(),
                        utilization: *u,
                        resets_at: Some(NOW + *reset),
                        duration: None,
                    }],
                    exhausted: false,
                })
                .collect();
            let costs = self
                .estimates
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            Arc::new(View::of(&obs, costs))
        }

        fn now(&self) -> OffsetDateTime {
            NOW
        }
    }

    fn pool(provider: Provider, plan: PlanTier) -> Pool {
        Pool {
            provider,
            billing: Billing::Subscription,
            plan_tier: Some(plan),
            max_concurrent: 4,
            effort_profile: EffortProfile::Auto,
            api_key_env: None,
            daily_budget_usd: None,
            monthly_budget_usd: None,
            use_while_away: false,
        }
    }

    fn agent(runtime: Runtime, pool: &str) -> AgentConfig {
        AgentConfig {
            runtime,
            model: None,
            pool: pool.into(),
            tier: Tier::Frontier,
            effort: None,
            acp: None,
            capabilities: None,
        }
    }

    fn config(strategy: Strategy) -> Config {
        Config {
            pools: BTreeMap::from([
                (
                    "claude-max".to_owned(),
                    pool(Provider::Anthropic, PlanTier::Max),
                ),
                ("chatgpt".to_owned(), pool(Provider::OpenAi, PlanTier::Plus)),
            ]),
            agents: BTreeMap::from([
                ("opus".to_owned(), agent(Runtime::Claude, "claude-max")),
                ("gpt".to_owned(), agent(Runtime::Codex, "chatgpt")),
            ]),
            routing: BTreeMap::from([(
                Phase::Implement,
                PhaseRouting {
                    strategy,
                    agents: vec!["opus".into(), "gpt".into()],
                    weights: BTreeMap::from([("opus".to_owned(), 3), ("gpt".to_owned(), 1)]),
                },
            )]),
            quota: QuotaSwitches::default(),
            debate: openchef_core::Debate::default(),
            tui: openchef_config::Tui::default(),
            models: openchef_config::Models::default(),
            unattended: openchef_config::Unattended::default(),
            workspace: openchef_config::Workspace::default(),
            chef: openchef_config::Chef::default(),
            sandbox: openchef_config::Sandbox::default(),
            retention: openchef_config::Retention::default(),
            memory: openchef_config::Memory::default(),
            clis_off: std::collections::BTreeSet::new(),
        }
    }

    fn route(
        r: &QuotaRouter,
        imp: Importance,
        pin: Option<&str>,
        exclude: &[&str],
    ) -> Result<openchef_engine::Agent, openchef_engine::NoAgent> {
        let (task, step) = work(imp, pin);
        let exclude: Vec<String> = exclude.iter().map(|p| (*p).to_owned()).collect();
        r.route(&task, &step, &exclude)
    }

    /// A task (pinned to `pin`) and its step of importance `imp`.
    fn work(imp: Importance, pin: Option<&str>) -> (openchef_core::Task, Step) {
        let mut task = crate::policy::tests::test_task(
            std::path::Path::new("/w"),
            openchef_core::PermissionMode::Manual,
        );
        task.agent_pin = pin.map(str::to_owned);
        let step = Step {
            task_id: task.id.clone(),
            index: 1,
            title: "s".into(),
            prompt: "p".into(),
            files: Vec::new(),
            builds_on: Vec::new(),
            cli: None,
            verify: None,
            importance: imp,
            status: StepStatus::Pending,
            retries: 0,
            verified_commit: None,
            updated_at: NOW,
        };
        (task, step)
    }

    /// D-069: Chef's `reassign` by runtime takes the router's pick among that runtime's
    /// agents, under the same capacity and pin rules; when none fits, the router's reason.
    /// D-096: a task that needs audio goes only to an agent that takes it in; a pinned
    /// agent without it, a reassignment to one, or no such agent at all is refused
    /// with the reason.
    #[test]
    fn a_task_goes_only_to_an_agent_that_takes_in_what_it_needs() {
        use openchef_core::Capability::{Audio, Image};
        let mut cfg = config(Strategy::Ordered);
        if let Some(gpt) = cfg.agents.get_mut("gpt") {
            gpt.capabilities = Some(vec![Audio, Image]);
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let (mut task, step) = work(Importance::Normal, None);
        assert_eq!(r.route(&task, &step, &[]).unwrap().name, "opus");
        task.needs = vec![Audio];
        assert_eq!(r.route(&task, &step, &[]).unwrap().name, "gpt");
        let err = r.admit_named(&task, "opus").unwrap_err();
        assert!(err.contains("does not take in audio"), "{err}");
        assert_eq!(r.admit_named(&task, "gpt").unwrap().name, "gpt");
        task.agent_pin = Some("opus".into());
        let err = r.route(&task, &step, &[]).unwrap_err();
        assert!(
            err.reason.contains("agent opus does not take in audio"),
            "{}",
            err.reason
        );
        task.agent_pin = None;
        task.needs = vec![Audio, openchef_core::Capability::Video];
        let err = r.route(&task, &step, &[]).unwrap_err();
        assert!(
            err.reason.contains("gpt does not take in video"),
            "{}",
            err.reason
        );
        assert!(!err.quota, "waiting does not help");
    }

    /// Chef picks a model, and it runs under the name of the CLI's first agent: the work
    /// counts for the agent that has the model.
    #[test]
    fn work_counts_for_the_agent_whose_model_did_it() {
        let mut cfg = config(Strategy::Auto);
        let q = Arc::new(FakeQuota::default()) as Arc<dyn QuotaSource>;
        let own = |cfg: &mut Config, name: &str, model: &str| {
            let mut a = cfg.agents["opus"].clone();
            a.model = Some(model.into());
            cfg.agents.insert(name.into(), a);
        };
        own(&mut cfg, "opus", "opus");
        own(&mut cfg, "sonnet", "sonnet");
        own(&mut cfg, "sonnet-2", "sonnet");
        let r = QuotaRouter::new(&cfg, q);
        for (agent, model, want) in [
            ("opus", Some("sonnet"), "sonnet"),
            ("opus", Some("opus"), "opus"),
            ("sonnet-2", Some("sonnet"), "sonnet-2"),
            // No agent has it, or nobody said which one ran.
            ("opus", Some("fable"), "opus"),
            ("opus", None, "opus"),
        ] {
            let mut done = openchef_store::FinishedAttempt {
                agent: agent.into(),
                runtime: "claude".into(),
                model: model.map(str::to_owned),
                title: "s".into(),
                files: Vec::new(),
                verified: true,
                findings: 0,
            };
            r.credit(&mut done);
            assert_eq!(done.agent, want, "{agent} ran {model:?}");
        }
    }

    /// D-146: between agents with about the same quota left, the one whose work failed
    /// often comes second; with the memory off, its record does not count.
    #[test]
    fn a_poor_track_record_gives_the_step_to_the_other_agent() {
        let mut cfg = config(Strategy::Auto);
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let quota = || Arc::clone(&q) as Arc<dyn QuotaSource>;
        let first = |r: &QuotaRouter| route(r, Importance::Normal, None, &[]).unwrap().name;
        let r = QuotaRouter::new(&cfg, quota());
        let favourite = first(&r);
        let failed = openchef_store::FinishedAttempt {
            agent: favourite.clone(),
            runtime: "claude".into(),
            model: None,
            title: "s".into(),
            files: Vec::new(),
            verified: false,
            findings: 1,
        };
        let record = crate::memory::Tracks::of(&vec![failed; 6]);
        r.set_tracks(record.clone());
        assert_ne!(first(&r), favourite);

        cfg.memory.enabled = false;
        let off = QuotaRouter::new(&cfg, quota());
        off.set_tracks(record);
        assert_eq!(first(&off), favourite);
    }

    #[test]
    fn reassign_by_runtime_routes_within_the_runtime() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 1;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let (task, step) = work(Importance::Normal, None);
        let gpt = r.route_runtime(&task, &step, "codex").unwrap();
        assert_eq!(
            gpt.name, "gpt",
            "the ordered strategy alone would pick opus"
        );
        r.attempt_started(&task.id, 1, "gpt");
        let full = r.route_runtime(&task, &step, "codex").unwrap_err();
        assert!(full.reason.contains("is full (1/1 sessions)"), "{full}");
        let none = r.route_runtime(&task, &step, "agy").unwrap_err();
        assert!(none.reason.contains("agy"), "{none}");
        let (pinned, step) = work(Importance::Normal, Some("opus"));
        let away = r.route_runtime(&pinned, &step, "codex").unwrap_err();
        assert!(away.reason.contains("pinned to opus"), "{away}");
        assert_eq!(
            r.route_runtime(&pinned, &step, "claude").unwrap().name,
            "opus"
        );
    }

    /// D-092, #484: Chef's model runs on its CLI's agent, not another CLI's, and never
    /// over the user's `/model` pin.
    #[test]
    fn chefs_model_runs_on_its_cli_unless_the_user_pinned_one() {
        use openchef_config::{Column, Pin, Runtime, Target};
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(
            &config(Strategy::Ordered),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let (mut task, step) = work(Importance::Normal, None);
        task.model_pin = Some("codex:gpt-6-luna".into());
        let routed = r.route(&task, &step, &[]).unwrap();
        assert_eq!(
            (routed.name.as_str(), routed.model.as_deref()),
            ("gpt", Some("gpt-6-luna")),
            "#484: Chef's model keeps the step on its CLI; ordered alone picks opus"
        );
        let gpt = r.route_runtime(&task, &step, "codex").unwrap();
        assert_eq!(gpt.model.as_deref(), Some("gpt-6-luna"));
        let claude = r.route_runtime(&task, &step, "claude").unwrap();
        assert_ne!(claude.model.as_deref(), Some("gpt-6-luna"));
        assert_eq!(
            r.admit_named(&task, "gpt").unwrap().model.as_deref(),
            Some("gpt-6-luna")
        );
        let mut models = openchef_config::Models::default();
        for col in Column::ALL {
            models.pins.insert(
                (*col, Target::Runtime(Runtime::Codex)),
                Pin {
                    model: Some("gpt".into()),
                    effort: None,
                },
            );
        }
        r.set_models(models);
        assert_ne!(
            r.admit_named(&task, "gpt").unwrap().model.as_deref(),
            Some("gpt-6-luna"),
            "the user's pin wins"
        );
        let away_from = openchef_engine::Avoid::runtimes(["claude"]);
        let reviewer = r.route_independent(&task, &step, &away_from).unwrap();
        assert_eq!(
            reviewer.model.as_deref(),
            Some("gpt"),
            "for a reviewer too, and never Chef's pick for the work"
        );
    }

    /// D-108: a step whose CLI Chef chose goes on elsewhere when that CLI is spent or
    /// ran out on it, waits for a busy one, and never leaves the user's own pin.
    #[test]
    fn chefs_pick_fails_over_and_the_users_does_not() {
        let cfg = config(Strategy::Ordered);
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let ran_out = ["claude-max".to_owned()];
        let (by_agent, step) = work(Importance::Normal, Some("opus"));
        let mut by_model = by_agent.clone();
        by_model.agent_pin = None;
        by_model.model_pin = Some("claude:opus".into());
        for mut task in [by_agent, by_model] {
            let user = r.route(&task, &step, &ran_out);
            assert!(user.is_err(), "the user's choice waits: {user:?}");
            task.chef_pick = true;
            assert_eq!(r.route(&task, &step, &[]).unwrap().name, "opus");
            assert_eq!(r.route(&task, &step, &ran_out).unwrap().name, "gpt");
            assert_eq!(r.admit_named(&task, "gpt").unwrap().name, "gpt");
        }
        let (mut task, step) = work(Importance::Normal, Some("opus"));
        task.chef_pick = true;
        assert!(r.stands_in(&task, &step).is_none(), "the pick holds");
        q.set("claude-max", 1.0, H4);
        assert_eq!(
            r.route(&task, &step, &[]).unwrap().name,
            "gpt",
            "spent before the step started"
        );
        // Chef and the user hear it: Chef told them who does the work.
        let (agent, why) = r.stands_in(&task, &step).unwrap();
        assert!(
            agent.name == "gpt" && why.contains("opus: exhausted"),
            "{why}"
        );
        task.chef_pick = false;
        assert!(r.stands_in(&task, &step).is_none(), "the user's waits");
    }

    /// D-150: Chef picks one model for a pipeline. When its CLI is full, a step of a team
    /// task goes to another CLI; one of an isolated task waits for the pick.
    #[test]
    fn a_team_step_does_not_wait_for_chefs_busy_pick() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 1;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let (mut task, step) = work(Importance::Normal, Some("opus"));
        task.chef_pick = true;
        r.attempt_started(&task.id, 1, "opus");
        assert!(r.route(&task, &step, &[]).is_err(), "it comes free soon");
        task.mode = openchef_core::Mode::Team;
        assert_eq!(r.route(&task, &step, &[]).unwrap().name, "gpt");
        task.chef_pick = false;
        assert!(r.route(&task, &step, &[]).is_err(), "the user's pin holds");
    }

    /// D-153: the CLI the plan names for a step takes it, in place of Chef's pick for the
    /// task. A busy one is waited for, a spent one is replaced, and the user's pin wins.
    #[test]
    fn a_step_goes_to_the_cli_its_plan_names() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 1;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        assert!(
            r.clis().contains(&"`codex` (gpt)".to_owned()),
            "{:?}",
            r.clis()
        );
        let (mut task, mut step) = work(Importance::Normal, None);
        task.mode = openchef_core::Mode::Team;
        task.model_pin = Some("claude:opus".into());
        task.chef_pick = true;
        for (named, takes) in [
            (Some("codex"), "gpt"),
            (Some("GPT"), "gpt"),
            (Some("nobody"), "opus"),
            (None, "opus"),
        ] {
            step.cli = named.map(str::to_owned);
            assert_eq!(r.route(&task, &step, &[]).unwrap().name, takes, "{named:?}");
        }
        step.cli = Some("codex".into());
        assert_eq!(
            r.route(&task, &step, &["chatgpt".into()]).unwrap().name,
            "opus"
        );
        r.attempt_started(&task.id, 1, "gpt");
        assert!(r.route(&task, &step, &[]).is_err(), "it comes free soon");
        q.set("chatgpt", 1.0, H4);
        assert_eq!(r.route(&task, &step, &[]).unwrap().name, "opus", "spent");
        assert!(r.stands_in(&task, &step).is_some(), "and that is said");
        task.chef_pick = false;
        assert_eq!(r.route(&task, &step, &[]).unwrap().name, "opus");
    }

    /// D-097: the user's `/model` pin to a fast model runs normal work on that CLI
    /// (#501), and wins over an agent Chef pinned there (#500); Chef sees the pin.
    #[test]
    fn the_users_model_pin_wins_over_tiers_and_chefs_agent_pin() {
        use openchef_config::{Column, Pin, Runtime, Target};
        let mut cfg = config(Strategy::Ordered);
        // Named, so the haiku pin rules it out (#563: one with no model would run haiku).
        cfg.agents.get_mut("opus").unwrap().model = Some("opus".into());
        cfg.agents.insert(
            "haiku".into(),
            AgentConfig {
                model: Some("haiku".into()),
                tier: Tier::Fast,
                ..agent(Runtime::Claude, "claude-max")
            },
        );
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let mut models = openchef_config::Models::default();
        for col in Column::ALL {
            models.pins.insert(
                (*col, Target::Runtime(Runtime::Claude)),
                Pin {
                    model: Some("haiku".into()),
                    effort: None,
                },
            );
        }
        r.set_models(models);
        assert_eq!(r.user_pins("claude-max"), vec!["claude: haiku".to_owned()]);
        assert_eq!(r.user_pins("chatgpt"), Vec::<String>::new());

        let (mut task, step) = work(Importance::Normal, None);
        task.model_pin = Some("claude:opus".into());
        let routed = r.route(&task, &step, &[]).unwrap();
        assert_eq!(
            (routed.name.as_str(), routed.model.as_deref()),
            ("haiku", Some("haiku")),
            "#501: a normal step on a CLI pinned to a fast model is not refused"
        );

        let (pinned, step) = work(Importance::Normal, Some("opus"));
        let routed = r.route(&pinned, &step, &[]).unwrap();
        assert_eq!(
            (routed.name.as_str(), routed.model.as_deref()),
            ("opus", Some("haiku")),
            "#500: Chef's agent pin does not get around the user's model pin"
        );
    }

    /// The `acp` row's effort binds an ACP agent; its model only the agent that names it.
    #[test]
    fn the_acp_rows_pin_binds_an_acp_agent() {
        use openchef_config::{Column, Pin, Runtime, Target};
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.insert(
            "qwen-code".into(),
            AgentConfig {
                acp: Some(openchef_config::AcpCommand {
                    id: "qwen-code".into(),
                    command: "/bin/qwen".into(),
                    args: vec!["--acp".into()],
                    confined_only: false,
                }),
                ..agent(Runtime::Acp, "chatgpt")
            },
        );
        let r = QuotaRouter::new(&cfg, Arc::new(FakeQuota::default()) as Arc<dyn QuotaSource>);
        let mut models = openchef_config::Models::default();
        for col in Column::ALL {
            models.pins.insert(
                (*col, Target::Runtime(Runtime::Acp)),
                Pin {
                    model: Some("another-agents".into()),
                    effort: Some(openchef_core::Effort::Low),
                },
            );
        }
        let a = r.agent_named("qwen-code").unwrap();
        let pin = r.pin_of(&a, &models).unwrap();
        assert_eq!(
            (pin.model, pin.effort),
            (None, Some(openchef_core::Effort::Low))
        );
    }

    /// #563: a model the user pins from the CLI's own list runs on the CLI's agent
    /// that names no model; an agent that names another model stays out.
    #[test]
    fn an_agent_without_a_model_runs_its_clis_pin() {
        use openchef_config::{Column, Pin, Runtime, Target};
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.insert(
            "gpt5".into(),
            AgentConfig {
                model: Some("gpt-5".into()),
                ..agent(Runtime::Codex, "chatgpt")
            },
        );
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let mut models = openchef_config::Models::default();
        for col in Column::ALL {
            models.pins.insert(
                (*col, Target::Runtime(Runtime::Codex)),
                Pin {
                    model: Some("gpt-6-luna".into()),
                    effort: None,
                },
            );
        }
        r.set_models(models);
        let (task, step) = work(Importance::Normal, None);
        let routed = r.route_runtime(&task, &step, "codex").unwrap();
        assert_eq!(
            (routed.name.as_str(), routed.model.as_deref()),
            ("gpt", Some("gpt-6-luna"))
        );
        let models = r.models();
        let named = r.agent_named("gpt5").unwrap();
        assert!(r.pinned_away(&named, &models), "gpt5 names gpt-5");
        assert!(!r.pinned_away(&r.agent_named("gpt").unwrap(), &models));
    }

    /// D-093: a paid pool is a fallback, and while the user is away it is not used
    /// unless `use_while_away` says so.
    #[test]
    fn a_paid_pool_is_a_fallback_and_kept_home_while_away() {
        let mut cfg = config(Strategy::Ordered);
        cfg.pools.insert(
            "paid".into(),
            Pool {
                billing: Billing::Api,
                api_key_env: Some("KEY".into()),
                daily_budget_usd: Some(5.0),
                ..pool(Provider::OpenAi, PlanTier::Api)
            },
        );
        cfg.agents
            .insert("metered".into(), agent(Runtime::Codex, "paid"));
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let (mut task, step) = work(Importance::Normal, None);
        assert_ne!(r.route(&task, &step, &[]).unwrap().name, "metered");
        let others = ["claude-max".to_owned(), "chatgpt".to_owned()];
        assert_eq!(
            r.route(&task, &step, &others).unwrap().name,
            "metered",
            "the paid pool when nothing else can work"
        );
        task.unattended = true;
        let away = r.route(&task, &step, &others).unwrap_err();
        assert!(
            away.reason.contains("not used while you are away"),
            "{away}"
        );
        // Neither as a reviewer nor when Chef names it.
        let free = openchef_engine::Avoid {
            runtimes: Vec::new(),
            pools: others.to_vec(),
        };
        let review = r.route_independent(&task, &step, &free).unwrap_err();
        assert!(
            review.reason.contains("not used while you are away"),
            "{review}"
        );
        let named = r.admit_named(&task, "metered").unwrap_err();
        assert!(named.contains("not used while you are away"), "{named}");
        task.unattended = false;
        assert_eq!(
            r.route_independent(&task, &step, &free).unwrap().name,
            "metered"
        );
        assert_eq!(r.admit_named(&task, "metered").unwrap().name, "metered");
        task.unattended = true;
        cfg.pools.get_mut("paid").unwrap().use_while_away = true;
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        assert_eq!(r.route(&task, &step, &others).unwrap().name, "metered");
    }

    const H4: Duration = Duration::from_hours(4);

    #[test]
    fn routing_follows_quota() {
        let q = Arc::new(FakeQuota::default());
        let r = QuotaRouter::new(
            &config(Strategy::Auto),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let pick = |want: &str| {
            let a = route(&r, Importance::Normal, None, &[]).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(a.name, want);
        };
        // More headroom wins.
        q.set("claude-max", 0.80, H4);
        q.set("chatgpt", 0.30, H4);
        pick("gpt");
        q.set("claude-max", 0.20, H4);
        q.set("chatgpt", 0.50, H4);
        pick("opus");
        // An exhausted pool takes nothing.
        q.set("claude-max", 1.0, Duration::from_hours(2));
        pick("gpt");
        // Admission: the step does not fit gpt's headroom with the margin; opus has room.
        q.set("claude-max", 0.50, H4);
        q.set("chatgpt", 0.75, H4);
        q.estimate("chatgpt", 0.25);
        q.estimate("claude-max", 0.25);
        pick("opus");
        // Red takes small steps only.
        q.set("claude-max", 0.95, H4);
        q.set("chatgpt", 0.90, H4);
        q.estimate("chatgpt", 0.04);
        q.estimate("claude-max", 0.10);
        pick("gpt");
        // The engine's exclusion (ran out on this step) is respected.
        assert!(
            route(&r, Importance::Normal, None, &["chatgpt"]).is_err(),
            "opus cannot take the step and gpt is excluded"
        );
        // Nothing fits: wait until the earliest reset.
        q.set("claude-max", 1.0, Duration::from_hours(3));
        q.set("chatgpt", 1.0, Duration::from_hours(2));
        let na = route(&r, Importance::Normal, None, &[]).unwrap_err();
        assert_eq!(na.resume_at, Some(NOW + Duration::from_hours(2)), "{na}");
    }

    #[test]
    fn pinned_agent_is_admitted_not_chosen() {
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.9, Duration::from_hours(1));
        q.set("chatgpt", 0.1, Duration::from_hours(1));
        let r = QuotaRouter::new(
            &config(Strategy::Auto),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        // A pin overrides the better-scored gpt.
        let a = route(&r, Importance::Normal, Some("opus"), &[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.name, "opus");
        q.set("claude-max", 1.0, Duration::from_hours(1));
        let na = route(&r, Importance::Normal, Some("opus"), &[]).unwrap_err();
        assert_eq!(na.resume_at, Some(NOW + Duration::from_hours(1)), "{na}");
        let na = route(&r, Importance::Normal, Some("ghost"), &[]).unwrap_err();
        assert!(na.reason.contains("not configured"), "{na}");
    }

    #[test]
    fn weighted_shares_and_effort() {
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(
            &config(Strategy::Weighted),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let mut opus = 0;
        for _ in 0..40 {
            let a = route(&r, Importance::Normal, None, &[]).unwrap_or_else(|e| panic!("{e}"));
            if a.name == "opus" {
                opus += 1;
            }
        }
        assert!(
            (29..=31).contains(&opus),
            "weighted 3:1 over 40 steps: {opus}"
        );

        // Effort: a Plus plan under pressure is frugal; Max with room is not.
        q.set("chatgpt", 0.7, H4);
        let r = QuotaRouter::new(
            &config(Strategy::Ordered),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let a = route(&r, Importance::High, Some("gpt"), &[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.effort, Some(Effort::Low), "plus, yellow, high importance");
        let a = route(&r, Importance::High, Some("opus"), &[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.effort, Some(Effort::High), "max, green, high importance");
    }

    #[test]
    fn reviewers_come_from_another_provider() {
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.9, H4);
        let r = QuotaRouter::new(
            &config(Strategy::Auto),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let mut task = crate::policy::tests::test_task(
            std::path::Path::new("/w"),
            openchef_core::PermissionMode::Manual,
        );
        task.agent_pin = Some("opus".into());
        let step = Step {
            task_id: task.id.clone(),
            index: 1,
            title: "s".into(),
            prompt: "p".into(),
            files: Vec::new(),
            builds_on: Vec::new(),
            cli: None,
            verify: None,
            importance: Importance::Normal,
            status: StepStatus::Running,
            retries: 0,
            verified_commit: None,
            updated_at: NOW,
        };
        // gpt has less headroom, but it is the only other provider; the pin is ignored.
        let a = r
            .route_independent(&task, &step, &openchef_engine::Avoid::runtimes(["claude"]))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(a.name, "gpt");
        q.set("chatgpt", 1.0, H4);
        let no = r
            .route_independent(&task, &step, &openchef_engine::Avoid::runtimes(["claude"]))
            .expect_err("never the same provider");
        assert!(no.quota, "gpt exists but quota refuses it: {no:?}");
        let none = r
            .route_independent(
                &task,
                &step,
                &openchef_engine::Avoid::runtimes(["claude", "codex"]),
            )
            .expect_err("nobody is left");
        assert!(!none.quota, "no candidate at all is not a quota refusal");
    }

    /// An agent whose account refused a turn waits half an hour while another can work:
    /// in a long trial every review it was given was lost. Alone it is tried again.
    #[test]
    fn an_agent_its_account_refuses_is_passed_over() {
        use openchef_runtime::FailureKind::{Auth, NotInPlan};
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.9, H4);
        let failures = crate::clis::Failures::default();
        let r = QuotaRouter::new(
            &config(Strategy::Auto),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        )
        .with_failures(failures.clone());
        let (task, step) = work(Importance::High, None);
        let names = || {
            let work = r.route(&task, &step, &[]);
            let review = r.route_independent(&task, &step, &openchef_engine::Avoid::default());
            [work, review].map(|a| a.unwrap_or_else(|e| panic!("{e}")).name)
        };
        assert_eq!(names(), ["opus", "opus"], "it has the most headroom");
        failures.failed("claude", Some("fable"), NotInPlan, "no", NOW);
        assert_eq!(names(), ["opus", "opus"], "it would run another model");
        failures.failed("claude", None, NotInPlan, "no", NOW);
        assert_eq!(names(), ["gpt", "gpt"]);
        failures.failed("codex", None, Auth, "signed out", NOW);
        assert_eq!(names(), ["opus", "opus"], "nobody works: as before");
        failures.worked("codex", None);
        failures.failed("claude", None, NotInPlan, "no", NOW - time::Duration::HOUR);
        assert_eq!(names(), ["opus", "opus"], "the plan may be another one now");
    }

    /// Seen live: with the only working agent busy on another step, a team's step went to
    /// the agent whose account had just refused its model, and stopped the task there.
    #[test]
    fn a_refused_agent_is_no_way_around_a_busy_one() {
        use openchef_runtime::FailureKind::NotInPlan;
        let mut cfg = config(Strategy::Auto);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 1;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let failures = crate::clis::Failures::default();
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>)
            .with_failures(failures.clone());
        let (task, step) = work(Importance::High, None);
        failures.failed("codex", None, NotInPlan, "no", NOW);
        r.attempt_started(&task.id, 1, "opus");
        let no = r.route(&task, &step, &[]).unwrap_err();
        assert!(no.quota, "it waits for opus: {no:?}");
        let team = openchef_core::Task {
            agent_pin: Some("opus".into()),
            chef_pick: true,
            mode: openchef_core::Mode::Team,
            ..task.clone()
        };
        assert!(r.route(&team, &step, &[]).is_err(), "nor for Chef's pick");
        q.set("claude-max", 1.0, H4);
        let name = r.route(&task, &step, &[]).unwrap().name;
        assert_eq!(name, "gpt", "opus is spent: the account may have changed");
    }

    /// Seen live: Chef's model was refused while planning, and two steps went to it again.
    #[test]
    fn chefs_pick_goes_elsewhere_when_its_account_refuses_it() {
        use openchef_runtime::FailureKind::NotInPlan;
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let failures = crate::clis::Failures::default();
        let r = QuotaRouter::new(
            &config(Strategy::Auto),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        )
        .with_failures(failures.clone());
        let (mut task, step) = work(Importance::High, None);
        task.model_pin = Some("codex:mini".into());
        task.chef_pick = true;
        let name = |task: &openchef_core::Task| r.route(task, &step, &[]).unwrap().name;
        assert_eq!(name(&task), "gpt");
        failures.failed("codex", Some("mini"), NotInPlan, "no", NOW);
        assert_eq!(name(&task), "opus");
        let (_, why) = r.stands_in(&task, &step).unwrap();
        assert!(why.contains("the account of gpt"), "Chef is told: {why}");
        let users = openchef_core::Task {
            chef_pick: false,
            ..task.clone()
        };
        assert_eq!(name(&users), "gpt", "the user's own pick is tried again");
        // The same for a pinned agent.
        failures.failed("codex", None, NotInPlan, "no", NOW);
        task.agent_pin = Some("gpt".into());
        task.model_pin = None;
        assert_eq!(name(&task), "opus");
    }

    /// An `auto` pool in yellow or red lowers the debate it pays for (§7.5, D-040).
    #[test]
    fn pressure_from_auto_pools() {
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.7, H4);
        q.set("chatgpt", 0.1, H4);
        let mut cfg = config(Strategy::Auto);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        assert_eq!(
            r.pressure("claude-max").as_deref(),
            Some("pool claude-max is yellow")
        );
        assert_eq!(r.pressure("chatgpt"), None, "green has room");
        assert_eq!(r.pressure("unknown"), None);
        q.set("chatgpt", 0.9, H4);
        assert!(r.pressure("chatgpt").is_some(), "red");
        if let Some(p) = cfg.pools.get_mut("claude-max") {
            p.effort_profile = EffortProfile::Quality;
        }
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        assert_eq!(
            r.pressure("claude-max"),
            None,
            "only the auto profile adapts"
        );
    }

    /// R6.7d: a model pin narrows a runtime to that model, an effort pin overrides §7.4,
    /// a task's explicit agent pin wins, and importance's tier floor still binds.
    /// D-046: Chef is the strongest admitted agent (frontier before standard), at
    /// `high` unless its `/model` cell pins a model or effort.
    #[test]
    fn chef_is_the_strongest_admitted_agent() {
        use openchef_config::{Column, Pin, Target};
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.insert(
            "sonnet".to_owned(),
            AgentConfig {
                model: Some("sonnet".into()),
                tier: Tier::Standard,
                ..agent(Runtime::Claude, "claude-max")
            },
        );
        cfg.agents.get_mut("gpt").unwrap().model = Some("gpt-5".into());
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.10, H4);
        q.set("chatgpt", 0.10, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let chef = r.chef().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            chef.name, "opus",
            "the first frontier agent in configured order"
        );
        assert_eq!(chef.effort, Some(openchef_core::Effort::High));
        q.set("claude-max", 1.0, H4);
        let chef = r.chef().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(chef.name, "gpt", "an exhausted pool is skipped");
        q.set("claude-max", 0.10, H4);
        q.set("chatgpt", 0.10, H4);
        let mut models = openchef_config::Models::default();
        for col in [Column::Economy, Column::Balanced, Column::Quality] {
            models.pins.insert(
                (col, Target::Chef),
                Pin {
                    model: Some("sonnet".into()),
                    effort: Some(openchef_core::Effort::Low),
                },
            );
        }
        r.set_models(models);
        let chef = r.chef().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            (chef.name.as_str(), chef.effort),
            ("sonnet", Some(openchef_core::Effort::Low)),
            "the pin wins"
        );
        q.set("claude-max", 1.0, H4);
        assert!(r.chef().is_err(), "the pinned model's pool is exhausted");

        // A pin in one column only: gpt is stronger, but its pool runs in another column.
        q.set("claude-max", 0.10, H4);
        let mut models = openchef_config::Models::default();
        models.pins.insert(
            (Column::Balanced, Target::Chef),
            Pin {
                model: Some("sonnet".into()),
                effort: None,
            },
        );
        r.set_models(models);
        let chef = r.chef().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(chef.name, "sonnet", "the user's model beats a higher tier");
    }

    #[test]
    fn model_matrix_pins() {
        use openchef_config::{Column, Pin, Target};
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.get_mut("opus").unwrap().model = Some("opus".into());
        cfg.agents.insert(
            "sonnet".to_owned(),
            AgentConfig {
                model: Some("sonnet".into()),
                tier: Tier::Standard,
                ..agent(Runtime::Claude, "claude-max")
            },
        );
        cfg.routing
            .get_mut(&Phase::Implement)
            .unwrap()
            .agents
            .insert(0, "sonnet".into());
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.10, H4);
        q.set("chatgpt", 0.10, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let pick = |imp| route(&r, imp, None, &[]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            pick(Importance::Normal).name,
            "sonnet",
            "ordered: first in config order"
        );
        // claude-max is a Max plan on auto: the balanced column.
        let mut models = openchef_config::Models::default();
        models.pins.insert(
            (Column::Balanced, Target::Runtime(Runtime::Claude)),
            Pin {
                model: Some("opus".into()),
                effort: Some(openchef_core::Effort::Low),
            },
        );
        r.set_models(models.clone());
        let a = pick(Importance::Normal);
        assert_eq!(
            (a.name.as_str(), a.effort),
            ("opus", Some(openchef_core::Effort::Low)),
            "sonnet pinned away; the effort pin wins over §7.4"
        );
        assert_eq!(
            route(&r, Importance::Normal, Some("sonnet"), &[])
                .unwrap()
                .name,
            "sonnet",
            "a task's agent pin wins over the matrix"
        );
        // Pin claude to the standard-tier sonnet: a high step cannot use it, codex can.
        models.pins.insert(
            (Column::Balanced, Target::Runtime(Runtime::Claude)),
            Pin {
                model: Some("sonnet".into()),
                effort: None,
            },
        );
        r.set_models(models.clone());
        assert_eq!(
            pick(Importance::High).name,
            "gpt",
            "the tier floor still binds"
        );
        // One profile for every pool moves claude-max to the economy column, unpinned.
        models.profile = Some(EffortProfile::Economy);
        r.set_models(models);
        assert_eq!(pick(Importance::Normal).name, "sonnet");
    }

    /// D-065: below `spare_below` workers lean on Chef's pool less and less, so with
    /// more quota left there they still go elsewhere; off Chef's pool nothing changes.
    #[test]
    fn workers_spare_chefs_pool_below_spare_below() {
        let cfg = config(Strategy::Auto);
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.70, H4);
        q.set("chatgpt", 0.75, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let worker = || route(&r, Importance::Normal, None, &[]).unwrap().pool;
        assert_eq!(worker(), "claude-max", "more left there, and no Chef on it");
        assert!((r.spare_factor("claude-max") - 1.0).abs() < 1e-9);

        r.set_chef_pool(Some("claude-max".into()));
        assert!(
            (r.spare_factor("claude-max") - 0.5).abs() < 1e-9,
            "30 % left: halfway"
        );
        assert_eq!(worker(), "chatgpt", "Chef's pool is spared");
        assert!(
            (r.spare_factor("chatgpt") - 1.0).abs() < 1e-9,
            "other pools unchanged"
        );
        q.set("claude-max", 0.55, H4);
        assert!(
            (r.spare_factor("claude-max") - 1.0).abs() < 1e-9,
            "45 % left: not yet"
        );
        q.set("claude-max", 0.80, H4);
        assert!(
            r.spare_factor("claude-max").abs() < 1e-9,
            "at the reserve: closed"
        );
    }

    /// D-064: a pool at its `max_concurrent` (Chef's session included) takes no more
    /// workers; with every pool full the step routes again in 30 s; Chef itself is
    /// never refused for capacity.
    #[test]
    fn a_full_pool_takes_no_more_workers() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 1;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let worker = || route(&r, Importance::Normal, None, &[]);
        let task: TaskId = "aaaaaaaaaa".parse().unwrap();
        let first = worker().unwrap();
        r.attempt_started(&task, 1, &first.name);
        assert_eq!(r.busy(&first.pool), 1);
        let second = worker().unwrap();
        assert_ne!(second.pool, first.pool, "the full pool is skipped");
        r.attempt_started(&task, 2, &second.name);
        let none = worker().unwrap_err();
        assert!(none.reason.contains("is full (1/1 sessions)"), "{none}");
        let wait = none.resume_at.unwrap() - q.now();
        assert!(
            wait <= time::Duration::seconds(30) && wait > time::Duration::ZERO,
            "{wait}"
        );
        assert!(r.chef().is_ok(), "Chef is never refused for capacity");
        r.attempt_ended(1);
        assert_eq!(worker().unwrap().pool, first.pool, "a slot freed");
        // D-164: where Chef works in a pool of one, a worker still finds a place.
        r.set_chef_pool(Some(first.pool.clone()));
        assert_eq!(worker().unwrap().pool, first.pool);
        r.attempt_started(&task, 3, &first.name);
        assert!(worker().is_err(), "one worker, not two");
        r.attempt_ended(3);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 2;
        }
        r.set_config(cfg);
        assert_eq!(r.busy(&first.pool), 1, "else Chef's session counts");
    }

    /// D-167: Chef's session takes no reviewer's place, and a full pool says that it is
    /// only busy, unless what is left of it is Chef's.
    #[test]
    fn a_reviewer_waits_only_for_a_busy_pool() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 2;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        r.set_chef_pool(Some("claude-max".into()));
        let (task, step) = work(Importance::Normal, None);
        let avoid = openchef_engine::Avoid {
            runtimes: Vec::new(),
            pools: cfg
                .pools
                .keys()
                .filter(|p| *p != "claude-max")
                .cloned()
                .collect(),
        };
        let review = || r.route_independent(&task, &step, &avoid);
        let name = review().unwrap().name;
        r.attempt_started(&task.id, 1, &name);
        assert_eq!(r.busy("claude-max"), 2, "Chef's and the worker's");
        assert!(review().is_ok());
        r.attempt_started(&task.id, 2, &name);
        let no = review().unwrap_err();
        assert!(no.busy && no.quota, "{no}");
        // D-168: two steps on two CLIs do not wait for each other's session.
        r.under_review(2, true);
        assert!(review().is_ok(), "a session under review does nothing");
        assert_eq!(r.busy("claude-max"), 3, "no worker takes its place");
        r.under_review(2, false);
        assert!(review().is_err());
        q.set("claude-max", 0.99, H4);
        assert!(!review().unwrap_err().busy, "the rest is Chef's");
    }

    /// D-071: a reloaded configuration applies to the next routing decision: a raised
    /// `max_concurrent` takes another worker and a higher `spare_below` spares Chef's
    /// pool sooner; the running attempt keeps its slot.
    #[test]
    fn a_reloaded_config_applies_to_the_next_decision() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 1;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.55, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let task: TaskId = "aaaaaaaaaa".parse().unwrap();
        let first = route(&r, Importance::Normal, None, &[]).unwrap();
        r.attempt_started(&task, 1, &first.name);
        let mut more = cfg.clone();
        for p in more.pools.values_mut() {
            p.max_concurrent = 2;
        }
        let cfg = more.clone();
        r.set_config(more);
        assert_eq!(r.busy(&first.pool), 1, "the running attempt keeps its slot");
        assert_eq!(r.capacity(&first.pool), 2);
        assert_eq!(
            route(&r, Importance::Normal, None, &[]).unwrap().pool,
            first.pool,
            "the raised limit takes another worker"
        );

        r.set_chef_pool(Some("claude-max".into()));
        assert!(
            (r.spare_factor("claude-max") - 1.0).abs() < 1e-9,
            "45 % left, spare_below 40 %: not yet"
        );
        let mut sooner = cfg;
        sooner.chef.spare_below = 0.6;
        r.set_config(sooner);
        assert!(
            (r.spare_factor("claude-max") - 0.625).abs() < 1e-9,
            "45 % left, spare_below 60 %: (45 - 20) / (60 - 20)"
        );
    }

    /// D-131: a CLI the user turned off gets no step, no review, no pin and no Chef, and
    /// nothing waits for a reset that would not help; turned on again it works as before.
    #[test]
    fn a_turned_off_cli_gets_no_work() {
        let cfg = config(Strategy::Ordered);
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.10, H4);
        q.set("chatgpt", 0.10, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let off = |names: &[&str]| {
            r.set_config(Config {
                clis_off: names.iter().map(|n| (*n).to_owned()).collect(),
                ..cfg.clone()
            });
        };
        let step = |pin| route(&r, Importance::Normal, pin, &[]);
        assert_eq!(step(None).unwrap().name, "opus");
        assert_eq!(r.chef().unwrap().name, "opus");

        off(&["claude"]);
        assert_eq!(step(None).unwrap().name, "gpt");
        assert_eq!(r.chef().unwrap().name, "gpt");
        assert!(r.pool_off("claude-max") && !r.pool_off("chatgpt"));
        assert!(r.chef_successor("chatgpt", Some("opus")).is_err());
        let (task, one) = work(Importance::Normal, None);
        let refused = r.admit_named(&task, "opus").unwrap_err();
        assert!(refused.contains("turned off"), "{refused}");
        let review = r.route_independent(&task, &one, &openchef_engine::Avoid::runtimes(["codex"]));
        assert!(review.is_err(), "no review either");
        let pinned = step(Some("opus")).unwrap_err();
        assert!(pinned.reason.contains("/clis"), "{}", pinned.reason);
        assert_eq!(pinned.resume_at, None, "a reset does not turn it on");
        r.set_chef_runtime(Some("claude".into())).unwrap();
        assert_eq!(
            r.chef().unwrap().name,
            "gpt",
            "nor by the user's Chef choice"
        );
        r.set_chef_runtime(None).unwrap();

        off(&["claude", "codex"]);
        let none = r.chef().unwrap_err();
        assert!(none.reason.contains(super::TURNED_OFF), "{}", none.reason);
        assert_eq!(step(None).unwrap_err().resume_at, None);

        off(&[]);
        assert_eq!(step(None).unwrap().name, "opus");
        assert_eq!(r.chef().unwrap().name, "opus");
    }

    /// #245: a task that ends frees the slots of its attempts, also those whose
    /// `attempt_ended` never came (a cancel during the attempt); other tasks keep theirs.
    #[test]
    fn an_ended_task_frees_its_slots() {
        let mut cfg = config(Strategy::Ordered);
        for p in cfg.pools.values_mut() {
            p.max_concurrent = 2;
        }
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let agent = route(&r, Importance::Normal, None, &[]).unwrap();
        let cancelled: TaskId = "aaaaaaaaaa".parse().unwrap();
        let other: TaskId = "bbbbbbbbbb".parse().unwrap();
        r.attempt_started(&cancelled, 1, &agent.name);
        r.attempt_started(&other, 2, &agent.name);
        assert_eq!(r.busy(&agent.pool), 2);
        r.task_ended(&cancelled);
        assert_eq!(r.busy(&agent.pool), 1, "the cancelled task's slot is free");
        r.task_ended(&other);
        assert_eq!(r.busy(&agent.pool), 0);
    }

    /// An attempt of `task` started again on `agent`.
    fn started_again(task: &TaskId, q: &FakeQuota, agent: &str) -> openchef_engine::Event {
        let mut ev =
            openchef_engine::Event::new(task, q.now(), openchef_engine::EventKind::AttemptStarted);
        ev.attempt = Some(13);
        ev.agent = Some(agent.to_owned());
        ev
    }

    /// #245 through the event tap: a cancelled task frees its slot although its attempt
    /// sent no `attempt_ended`; needing attention frees it too (#485); waiting for quota
    /// keeps it.
    #[test]
    fn capacity_tap_frees_the_slots_of_a_cancelled_task() {
        use openchef_engine::{Event, EventKind, Sink as _};
        let cfg = config(Strategy::Ordered);
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.1, H4);
        let r = Arc::new(QuotaRouter::new(
            &cfg,
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        ));
        let tap = crate::chef::CapacityTap(Arc::clone(&r));
        let agent = route(&r, Importance::Normal, None, &[]).unwrap();
        let task: TaskId = "aaaaaaaaaa".parse().unwrap();
        let mut started = Event::new(&task, q.now(), EventKind::AttemptStarted);
        started.attempt = Some(12);
        started.agent = Some(agent.name.clone());
        tap.publish(started);
        let status = |s: &str| {
            let mut ev = Event::new(&task, q.now(), EventKind::TaskStatus);
            ev.status = Some(s.to_owned());
            ev
        };
        tap.publish(status("waiting_quota"));
        assert_eq!(r.busy(&agent.pool), 1, "not final: the slot stays");
        tap.publish(status("needs_attention"));
        assert_eq!(r.busy(&agent.pool), 0, "#485: needs attention frees it");
        tap.publish(started_again(&task, &q, &agent.name));
        tap.publish(status("cancelled"));
        assert_eq!(r.busy(&agent.pool), 0, "cancelled: the slot is free");
    }

    /// D-063: the next cheaper model for Chef stays on its pool and below its tier.
    #[test]
    fn chef_cheaper_stays_on_the_pool_below_the_tier() {
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.insert(
            "sonnet".to_owned(),
            AgentConfig {
                tier: Tier::Standard,
                ..agent(Runtime::Claude, "claude-max")
            },
        );
        cfg.agents.insert(
            "haiku".to_owned(),
            AgentConfig {
                tier: Tier::Fast,
                ..agent(Runtime::Claude, "claude-max")
            },
        );
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.5, H4);
        q.set("chatgpt", 0.1, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let opus = r.chef().unwrap();
        assert_eq!(opus.name, "opus");
        let next = r.chef_cheaper(&opus).unwrap();
        assert_eq!((next.name.as_str(), next.effort), ("sonnet", opus.effort));
        assert_eq!(r.chef_cheaper(&next).unwrap().name, "haiku");
        let haiku = r.chef_cheaper(&next).unwrap();
        assert!(
            r.chef_cheaper(&haiku).is_none(),
            "nothing below the fastest"
        );
    }

    /// R7.O3: Chef's successor leaves its pool, takes the nominated agent when it
    /// qualifies, else the most quota left among standard tier or better; a fast-tier
    /// agent never takes over, and with nobody left the first reset is given.
    #[test]
    fn chef_successor_prefers_the_nominee_then_quota() {
        let mut cfg = config(Strategy::Ordered);
        cfg.pools
            .insert("gemini".to_owned(), pool(Provider::Google, PlanTier::Pro));
        cfg.agents.insert(
            "gem".to_owned(),
            AgentConfig {
                tier: Tier::Standard,
                ..agent(Runtime::Agy, "gemini")
            },
        );
        cfg.pools
            .insert("cheap".to_owned(), pool(Provider::Google, PlanTier::Pro));
        cfg.agents.insert(
            "flash".to_owned(),
            AgentConfig {
                tier: Tier::Fast,
                ..agent(Runtime::Agy, "cheap")
            },
        );
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.10, H4);
        q.set("chatgpt", 0.60, H4);
        q.set("gemini", 0.20, H4);
        q.set("cheap", 0.0, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let next = |pref: Option<&str>| r.chef_successor("claude-max", pref);
        assert_eq!(
            next(None).unwrap().name,
            "gem",
            "most quota, fast tier skipped"
        );
        assert_eq!(next(Some("gpt")).unwrap().name, "gpt", "the nominee first");
        assert_eq!(
            next(Some("opus")).unwrap().name,
            "gem",
            "not from the leaving pool"
        );
        assert_eq!(
            next(None).unwrap().effort,
            Some(openchef_core::Effort::High)
        );
        q.set("chatgpt", 1.0, H4);
        q.set("gemini", 1.0, H4);
        let none = next(None).unwrap_err();
        assert!(none.resume_at.is_some(), "{none:?}");
    }

    /// #538, D-102: an ACP agent with no asking mode is never Chef, nor its successor,
    /// nor a runtime the user can choose for Chef, however much quota it has.
    #[test]
    fn a_confined_only_agent_is_never_chef() {
        let mut cfg = config(Strategy::Ordered);
        cfg.pools
            .insert("qwen-code".to_owned(), pool(Provider::Acp, PlanTier::Pro));
        cfg.agents.insert(
            "qwen-code".to_owned(),
            AgentConfig {
                acp: Some(openchef_config::AcpCommand {
                    id: "qwen-code".into(),
                    command: "qwen".into(),
                    args: vec!["--acp".into()],
                    confined_only: true,
                }),
                ..agent(Runtime::Acp, "qwen-code")
            },
        );
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.10, H4);
        q.set("chatgpt", 0.90, H4);
        q.set("qwen-code", 0.0, H4);
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        assert_eq!(r.chef_successor("claude-max", None).unwrap().name, "gpt");
        assert!(
            r.chef_successor("claude-max", Some("qwen-code"))
                .is_ok_and(|a| a.name == "gpt")
        );
        assert!(r.set_chef_runtime(Some("qwen-code".into())).is_err());
        assert!(r.chef_runtimes().iter().all(|c| c.runtime != "qwen-code"));
        q.set("claude-max", 1.0, H4);
        q.set("chatgpt", 1.0, H4);
        assert!(r.chef().is_err(), "qwen-code does not step in");
    }

    /// D-107: Cursor CLI is never Chef, whatever the configuration says; Grok Build under
    /// the same runtime name still may be.
    #[test]
    fn cursor_cli_is_never_chef() {
        let mut cfg = config(Strategy::Ordered);
        cfg.pools
            .insert("cursor".to_owned(), pool(Provider::Cursor, PlanTier::Pro));
        cfg.agents
            .insert("grok".to_owned(), agent(Runtime::Cursor, "cursor"));
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 1.0, H4);
        q.set("chatgpt", 1.0, H4);
        let router = |cursor_cli| {
            QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>)
                .with_cursor_cli(cursor_cli)
        };
        assert!(
            router(false)
                .set_chef_runtime(Some("cursor".into()))
                .is_ok()
        );
        let dated = router(true);
        assert!(dated.set_chef_runtime(Some("cursor".into())).is_err());
        assert!(dated.chef_runtimes().iter().all(|c| c.runtime != "cursor"));
        assert!(dated.chef().is_err(), "Cursor CLI does not step in");
        cfg.agents.retain(|name, _| name == "grok");
        let alone =
            QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>).with_cursor_cli(true);
        assert_eq!(
            alone.chef().unwrap_err().reason,
            super::NEVER_CHEF,
            "not quota"
        );
    }

    /// The quick panel's Chef row: a chosen runtime wins while one of its agents may
    /// work, the router's pick when none can; an unknown runtime is refused.
    #[test]
    fn chef_runs_on_the_runtime_the_user_chose() {
        let q = Arc::new(FakeQuota::default());
        let r = QuotaRouter::new(
            &config(Strategy::Ordered),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let home = r.chef().unwrap().name;
        let (runtime, name) = if home == "opus" {
            ("codex", "gpt")
        } else {
            ("claude", "opus")
        };
        r.set_chef_runtime(Some(runtime.into())).unwrap();
        assert_eq!(r.chef_runtime().as_deref(), Some(runtime));
        assert_eq!(r.chef().unwrap().name, name);
        let pool = if name == "opus" {
            "claude-max"
        } else {
            "chatgpt"
        };
        q.set(pool, 1.0, H4);
        assert_eq!(r.chef().unwrap().name, home, "chosen runtime out of quota");
        r.set_chef_runtime(None).unwrap();
        assert_eq!(r.chef_runtime(), None);
        assert!(r.set_chef_runtime(Some("gemini".into())).is_err());
    }

    /// #383: each runtime Chef may run on, with its pool's health and the share used; a
    /// runtime whose pool is exhausted is not ready and says when it is back.
    #[test]
    fn chef_runtimes_mark_a_pool_out_of_quota() {
        let q = Arc::new(FakeQuota::default());
        q.set("claude-max", 0.90, H4);
        q.set("chatgpt", 1.0, H4);
        let r = QuotaRouter::new(
            &config(Strategy::Ordered),
            Arc::clone(&q) as Arc<dyn QuotaSource>,
        );
        let all = r.chef_runtimes();
        let of = |name: &str| {
            all.iter()
                .find(|c| c.runtime == name)
                .unwrap_or_else(|| panic!("{name} missing from {all:?}"))
        };
        let claude = of("claude");
        assert_eq!(claude.pool, "claude-max");
        assert_eq!(claude.health, "red");
        assert_eq!(claude.used, Some(90));
        assert!(claude.ready);
        assert_eq!(claude.back_at, None);
        let codex = of("codex");
        assert_eq!(codex.health, "exhausted");
        assert!(!codex.ready);
        assert_eq!(codex.back_at, Some(NOW + H4));
        let runtimes: Vec<&str> = all.iter().map(|c| c.runtime.as_str()).collect();
        let mut unique = runtimes.clone();
        unique.dedup();
        assert_eq!(runtimes, unique, "one entry per runtime");
    }

    /// R7.C1b: with Chef's pool at the reserve, a worker step goes to another pool (or
    /// waits when pinned there), while Chef's own pick is still admitted; without a
    /// Chef pool, or above the reserve, nothing is reserved.
    #[test]
    fn chef_reserve_keeps_workers_off_chefs_pool() {
        let q = Arc::new(FakeQuota::default());
        let mut cfg = config(Strategy::Ordered);
        cfg.chef.reserve = 0.25;
        let r = QuotaRouter::new(&cfg, Arc::clone(&q) as Arc<dyn QuotaSource>);
        let chef = r.chef().unwrap();
        let other = if chef.pool == "claude-max" {
            ("chatgpt", "gpt")
        } else {
            ("claude-max", "opus")
        };
        q.set(&chef.pool, 0.8, H4);
        q.set(other.0, 0.1, H4);
        let worker = |pin: Option<&str>| route(&r, Importance::Normal, pin, &[]);
        assert_eq!(
            worker(Some(&chef.name)).unwrap().name,
            chef.name,
            "no Chef pool: nothing reserved"
        );
        assert_eq!(
            r.chef_reserve(&chef.pool),
            None,
            "no Chef pool: no reserve shown"
        );

        r.set_chef_pool(Some(chef.pool.clone()));
        assert_eq!(
            r.chef_reserve(&chef.pool),
            Some(0.25),
            "#145: shown on Chef's pool"
        );
        assert_eq!(r.chef_reserve(other.0), None, "#145: other pools unchanged");
        let err = worker(Some(&chef.name)).unwrap_err();
        assert!(err.reason.contains("reserved for Chef"), "{err:?}");
        assert!(
            err.resume_at.is_some(),
            "a pinned worker waits for the reset, not for the user: {err:?}"
        );
        assert_eq!(worker(None).unwrap().name, other.1, "routed elsewhere");
        assert_eq!(
            r.chef().unwrap().name,
            chef.name,
            "Chef's own pick admitted"
        );
        let (health, free) = r.room(&chef.pool);
        assert_eq!(health, openchef_quota::Health::Yellow);
        assert!((free - 0.2).abs() < 1e-9, "{free}");

        q.set(&chef.pool, 0.5, H4);
        assert_eq!(
            worker(Some(&chef.name)).unwrap().name,
            chef.name,
            "above the reserve"
        );
        q.set(&chef.pool, 0.8, H4);
        let task = crate::policy::tests::test_task(
            std::path::Path::new("/w"),
            openchef_core::PermissionMode::Manual,
        );
        let moved = r.admit_named(&task, &chef.name).unwrap_err();
        assert!(
            moved.contains("reserved for Chef"),
            "a reassignment keeps off the reserve too: {moved}"
        );
        assert_eq!(r.admit_named(&task, other.1).unwrap().name, other.1);
        r.set_chef_pool(None);
        assert_eq!(
            worker(Some(&chef.name)).unwrap().name,
            chef.name,
            "Chef off: reserve released"
        );
    }

    /// An ACP agent runs under its registry id: its row is not "none eligible".
    #[test]
    fn preview_finds_an_acp_agent() {
        use openchef_config::{Runtime, Target};
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.insert(
            "qwen-code".into(),
            AgentConfig {
                acp: Some(openchef_config::AcpCommand {
                    id: "qwen-code".into(),
                    command: "/bin/qwen".into(),
                    args: vec!["--acp".into()],
                    confined_only: false,
                }),
                ..agent(Runtime::Acp, "chatgpt")
            },
        );
        let r = QuotaRouter::new(&cfg, Arc::new(FakeQuota::default()) as Arc<dyn QuotaSource>);
        let p = r.preview(
            &openchef_config::Models::default(),
            &[Target::Runtime(Runtime::Acp)],
        );
        assert!(p.iter().all(|c| c.effort != "none eligible"), "{p:?}");
    }

    /// Chef starts at one effort in every column, and the matrix shows that one (#704).
    #[test]
    fn preview_shows_the_effort_chef_starts_with() {
        let cfg = config(Strategy::Ordered);
        let r = QuotaRouter::new(&cfg, Arc::new(FakeQuota::default()) as Arc<dyn QuotaSource>);
        let started = r.chef().unwrap().effort.unwrap().to_string();
        let shown = r.preview(
            &openchef_config::Models::default(),
            &[openchef_config::Target::Chef],
        );
        assert_eq!(shown.len(), 3);
        assert!(shown.iter().all(|x| x.effort == started), "{shown:?}");
    }

    #[test]
    fn preview_shows_what_each_cell_resolves_to() {
        use openchef_config::{Column, Pin, Target};
        let mut cfg = config(Strategy::Ordered);
        cfg.agents.get_mut("opus").unwrap().model = Some("opus".into());
        let r = QuotaRouter::new(&cfg, Arc::new(FakeQuota::default()) as Arc<dyn QuotaSource>);
        let mut models = openchef_config::Models::default();
        models.pins.insert(
            (Column::Quality, Target::Runtime(Runtime::Codex)),
            Pin {
                model: None,
                effort: Some(openchef_core::Effort::Low),
            },
        );
        let targets = [
            Target::Chef,
            Target::Runtime(Runtime::Claude),
            Target::Runtime(Runtime::Codex),
        ];
        let p = r.preview(&models, &targets);
        assert_eq!(p.len(), 9, "three columns by three rows");
        // Each row's column in use: the plan's own for `auto`, else the profile's.
        let plan = |a: &str| {
            let pool = &cfg.pools[&cfg.agents[a].pool];
            openchef_config::column(pool.effort_profile, pool.plan_tier).to_string()
        };
        assert_eq!(r.active_columns(&models, &targets)[1], plan("opus"));
        let all = openchef_config::Models {
            profile: Some(openchef_config::EffortProfile::Minimal),
            ..models.clone()
        };
        assert_eq!(r.active_columns(&all, &targets), ["economy"; 3]);
        let cell = |c: &str, t: &str| {
            p.iter()
                .find(|x| x.column == c && x.target == t)
                .unwrap()
                .clone()
        };
        assert_eq!(
            (
                cell("economy", "claude").model.as_str(),
                cell("economy", "claude").effort.as_str()
            ),
            ("opus", "low")
        );
        assert_eq!(
            cell("quality", "claude").effort,
            "high",
            "quality, normal importance"
        );
        assert_eq!(cell("quality", "codex").effort, "low", "pinned");
        assert_eq!(
            cell("balanced", "chef").effort,
            "high",
            "Chef plans at high importance"
        );

        // D-097: a CLI pinned to a fast model runs it; only a model no agent runs is
        // none eligible.
        cfg.agents.insert(
            "haiku".into(),
            AgentConfig {
                model: Some("haiku".into()),
                tier: Tier::Fast,
                ..agent(Runtime::Claude, "claude-max")
            },
        );
        let r = QuotaRouter::new(&cfg, Arc::new(FakeQuota::default()) as Arc<dyn QuotaSource>);
        let pin = |m: &str| Pin {
            model: Some(m.into()),
            effort: None,
        };
        models.pins.insert(
            (Column::Economy, Target::Runtime(Runtime::Claude)),
            pin("haiku"),
        );
        models.pins.insert(
            (Column::Economy, Target::Runtime(Runtime::Codex)),
            pin("gpt-0"),
        );
        let p = r.preview(&models, &targets);
        let cell = |c: &str, t: &str| p.iter().find(|x| x.column == c && x.target == t).unwrap();
        assert_eq!(cell("economy", "claude").model, "haiku");
        // #563: codex's only agent names no model, so it runs the one its row pins.
        assert_eq!(cell("economy", "codex").model, "gpt-0");
        assert_ne!(cell("economy", "codex").effort, "none eligible");
        models.pins.insert(
            (Column::Economy, Target::Runtime(Runtime::Claude)),
            pin("sonnet"),
        );
        let p = r.preview(&models, &targets);
        let cell = |c: &str, t: &str| p.iter().find(|x| x.column == c && x.target == t).unwrap();
        assert_eq!(
            cell("economy", "claude").effort,
            "none eligible",
            "every claude agent names another model"
        );

        // Chef pinned to a fast model runs it too (`chef_among` has no tier rule), so
        // the preview must not call it none eligible.
        for c in Column::ALL {
            models.pins.insert((*c, Target::Chef), pin("haiku"));
        }
        let p = r.preview(&models, &targets);
        let chef = p
            .iter()
            .find(|x| x.column == "economy" && x.target == "chef")
            .unwrap();
        assert_eq!(chef.model, "haiku");
        assert_ne!(chef.effort, "none eligible");
    }
}
