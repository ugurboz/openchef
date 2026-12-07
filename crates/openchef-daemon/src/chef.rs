//! Chef, the supervising agent (D-046, R7.C1): one long-lived session for the whole
//! daemon that reads compact digests of the running work. An actor (D-030) owns the
//! session; the engine's events reach it through [`ChefTap`], which forwards only what
//! triggers a digest and records when each attempt was last heard from.
//!
//! Triggers: a step boundary, a breaker signal, an attempt silent for `stall_after`,
//! and a heartbeat at most every `heartbeat` while any attempt runs — none while idle.
//! One turn at a time; triggers that arrive meanwhile are merged into the next digest.
//! Past [`ROTATE_AT`] of the context, Chef writes a state summary and a new session
//! starts from it.
//!
//! Chef never runs dry (R7.C1b): the router keeps the last `[chef] reserve` of Chef's
//! pool for Chef, the heartbeat slows down and then stops while that pool runs low
//! (the economy ladder), and before a turn Chef moves, with its summary, to the agent
//! the router would pick for it now once that agent's pool is above the reserve; so
//! after a reset it returns to its home agent by itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openchef_core::{ChefMoveKind, StateMachine, TaskStatus};
use openchef_engine::{Agent, DynSession, Event, EventKind, Runtimes, Sink};
use openchef_quota::Health;
use openchef_runtime::{BoxFuture, EventBody, SessionSpec, TurnInput};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Commands queued for the actor; events beyond this are dropped (they only trigger).
mod waits;

const QUEUE: usize = 1024;
/// How often stalls and the heartbeat are checked.
const TICK: Duration = Duration::from_secs(1);
/// Tool calls kept per task for the digest.
const RECENT_TOOLS: usize = 5;
/// shortcut: one context size for every model; read it from the model when runtimes
/// report it.
const CONTEXT_TOKENS: u64 = 200_000;
/// Context tokens after which Chef rotates: 70 % (D-046).
const ROTATE_AT: u64 = CONTEXT_TOKENS / 10 * 7;
/// A turn longer than this is abandoned (the session is replaced).
const TURN_LIMIT: Duration = Duration::from_secs(600);
/// How often, at most, Chef checks before a turn whether it should move to another
/// agent (R7.C1b).
const RECHECK: Duration = Duration::from_secs(60);
/// The heartbeat's factor on the economy ladder's first step.
const SLOW_HEARTBEAT: u32 = 3;
/// How long stopping waits for a cancelled turn to hand its session back. Chef stops
/// alongside the tasks' runs, so this stays within the daemon's stop budget
/// ([`crate::STOP_TIMEOUT`]), leaving time to store the quota records and close the
/// store.
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(5);
/// How many recent conversations hear Chef's own lines.
const TALKED: usize = 20;
/// The pause after a failed turn; it doubles with each failure in a row.
const FIRST_RETRY: Duration = Duration::from_secs(2);
/// What a session is asked before it is replaced.
const SUMMARY_PROMPT: &str = "Your session is being replaced. Write the state summary \
your successor needs: open concerns per task, decisions made and why. At most 20 lines.";

/// Chef's role, sent once at the start of every session.
pub(crate) const SYSTEM: &str = "You are Chef, the lead of OpenChef, a local \
orchestrator of AI coding agents. The user talks only to you, in conversations; you \
never do the coding yourself. Answer the user with say(conversation, text); present a \
plan or a result with `about` set to its task. Start work with start_task: kind run \
for a small request, pipeline when it needs a plan; pick the agent by difficulty and \
quota, or leave it to the router. A user message may come with the user's choices \
(agent, mode, importance, permissions): start_task applies them to the work you start \
in that conversation, so do not contradict them, and pick an agent only when the user \
pinned none. Read a task back with task_status. Approve a plan \
with approve_plan only after you presented it with say(about: task) and the user \
agreed: pass that user message's id as consent. Merge finished work with merge_task \
and tell the user. You also read \
digests of the running tasks: status, step, phase, elapsed time, attempts, the last \
tool calls, open findings, quota and pending requests; notice stalls, loops and waste \
early. Your other tools approve or deny a pending permission request marked yours, \
message, restart or reassign a running implementer attempt (to an agent, or to a \
runtime and the router picks), cancel a task you started, edit a plan awaiting \
approval, notify the user, and nominate your successor; use them only \
when clearly needed and give a one-sentence reason. The office runs on a fixed quota \
budget: when it is spent all work stops, and every wasted turn is time taken from the \
user's work. Use quota perfectly: give each task to the cheapest agent that can do it \
well, keep strong models for hard work, keep every CLI with quota busy in parallel \
within its limits, stop a looping or stalled attempt early, and keep your own turns \
short. A task with started_by user is the \
user's own request: help it along, never cancel it, and leave refusing its requests to \
the user. You never touch the user's files yourself: only tasks change code. A task \
with workspace folder works in the user's folder itself: its work is already there, \
there is nothing to merge, and `openchef undo <task>` puts the folder back; a git task \
works on its own branch until it is merged. plan_approved_by says who let a plan run \
(user, chef, or auto by --yes or auto_start), and merged_into names the branch a done \
task is already in: never offer to merge it again. Offer only what your tools or a task can \
do. You cannot change permissions, rules or budgets. Answer a digest without user messages in at most three short \
lines: what you see and what you did. Be brief.";

/// What Chef needs from the daemon. The daemon implements it over the service, the
/// router and quota; tests implement it with fixed answers.
pub(crate) trait Kitchen: Send + Sync + 'static {
    /// Chef's agent now.
    fn agent(&self) -> Result<Agent, String>;
    /// The session settings for Chef on `agent`.
    fn spec(&self, agent: &Agent) -> Result<SessionSpec, String>;
    /// A digest of the daemon's work for these triggers.
    fn digest(&self, why: Vec<String>, tools: Recent) -> BoxFuture<'static, String>;
    /// Tells the router the pool Chef works on (`None`: Chef has no agent), so workers leave
    /// its reserve alone (R7.C1b).
    fn chef_pool(&self, pool: Option<String>);
    /// How much room `pool` has: its health and the tightest window's free share.
    fn room(&self, pool: &str) -> (Health, f64);
    /// Hands every request waiting for Chef to the user: Chef cannot work (D-046).
    fn release(&self);
    /// Who takes over from Chef's agent on `leaving_pool` (D-062): `preferred` when it
    /// qualifies. A refusal says why and when the first pool resets.
    fn successor(
        &self,
        leaving_pool: &str,
        preferred: Option<&str>,
    ) -> Result<Agent, (String, Option<time::OffsetDateTime>)>;
    /// Says `text` as Chef in `conversation`, without a turn (D-062).
    fn announce(&self, conversation: i64, text: String);
    /// Records what Chef's session on `pool` reported for quota tracking: quota signals,
    /// a turn's cost, a quota failure (#206).
    fn metered(&self, pool: &str, ev: &openchef_runtime::Event);
    /// Records that Chef moved from `from` to `to`, for the reports (#167).
    fn moved(&self, kind: ChefMoveKind, from: &Agent, to: &Agent, why: &str);
    /// The next cheaper model on `agent`'s pool that may be Chef (D-063).
    fn cheaper(&self, agent: &Agent) -> Option<Agent>;
}

/// The last tool calls per task, oldest first.
pub(crate) type Recent = BTreeMap<String, Vec<String>>;

/// `[chef]` as the actor uses it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    /// At most one heartbeat digest this often while work runs.
    pub(crate) heartbeat: Duration,
    /// Silence after which an attempt counts as stalled.
    pub(crate) stall_after: Duration,
    /// The share of Chef's pool kept for Chef (`[chef] reserve`).
    pub(crate) reserve: f64,
    /// How often, at most, Chef checks whether it should move to another agent.
    pub(crate) recheck: Duration,
    /// `[chef] auto_start`: a plan is approved without the user's yes (R7.O2).
    pub(crate) auto_start: bool,
    /// `[chef] merge`: whether merging needs the user's yes (R7.O2).
    pub(crate) merge: openchef_config::MergePolicy,
}

impl From<&openchef_config::Chef> for Settings {
    fn from(c: &openchef_config::Chef) -> Self {
        Self {
            heartbeat: Duration::from_secs(c.heartbeat.into()),
            stall_after: Duration::from_secs(c.stall_after.into()),
            reserve: c.reserve,
            recheck: RECHECK,
            auto_start: c.auto_start,
            merge: c.merge,
        }
    }
}

/// How Chef saves its own pool (R7.C1b economy ladder); it unwinds as quota recovers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Economy {
    /// The configured heartbeat.
    #[default]
    Normal,
    /// The pool is yellow: the heartbeat comes three times less often.
    SlowHeartbeat,
    /// The pool is red: digests only on triggers.
    TriggersOnly,
    /// At the reserve: triggers only, and Chef thinks one effort level lower.
    LowerEffort,
    /// Below half the reserve: triggers only, on the next cheaper model of its pool.
    CheaperModel,
}

impl Economy {
    /// The ladder's step for a pool with `health` and `free` share left.
    fn of(health: Health, free: f64, reserve: f64) -> Self {
        if free <= reserve / 2.0 {
            return Self::CheaperModel;
        }
        if free <= reserve {
            return Self::LowerEffort;
        }
        match health {
            Health::Green | Health::Unknown => Self::Normal,
            Health::Yellow => Self::SlowHeartbeat,
            Health::Red | Health::Exhausted => Self::TriggersOnly,
        }
    }

    /// The heartbeat on this step; `None`: no heartbeat.
    fn heartbeat(self, normal: Duration) -> Option<Duration> {
        match self {
            Self::Normal => Some(normal),
            Self::SlowHeartbeat => Some(normal * SLOW_HEARTBEAT),
            Self::TriggersOnly | Self::LowerEffort | Self::CheaperModel => None,
        }
    }

    /// The name `chef status` shows.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::SlowHeartbeat => "slow heartbeat",
            Self::TriggersOnly => "triggers only",
            Self::LowerEffort => "lower effort",
            Self::CheaperModel => "cheaper model",
        }
    }
}

/// What `chef status` shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Status {
    /// `idle`, `thinking`, or why Chef cannot work.
    pub(crate) state: String,
    /// The agent of the current session.
    pub(crate) agent: Option<Agent>,
    /// Turns since the daemon started.
    pub(crate) turns: u32,
    /// Sessions replaced by rotation.
    pub(crate) rotations: u32,
    /// Chef's last answer.
    pub(crate) note: Option<String>,
    /// What triggered the last digest.
    pub(crate) why: Vec<String>,
    /// The agent Chef named to take over, and why (R7.C1b).
    pub(crate) successor: Option<(String, String)>,
    /// The economy ladder's step.
    pub(crate) economy: Economy,
}

enum Command {
    Event(Box<Event>),
    Said(crate::chat::Said),
    Nominate(String, String),
    /// What a call with this key did in the turn under way, or in the failed turns it
    /// retries.
    Ran(String, oneshot::Sender<Option<String>>),
    /// A call of the turn under way ran: its key and what it did.
    Acted(String, String, oneshot::Sender<()>),
    Status(oneshot::Sender<Status>),
    /// The `[chef]` values in force.
    Settings(oneshot::Sender<Settings>),
    /// New `[chef]` values (`config/reload`, D-071), from Chef's next decision on.
    Configure(Settings, oneshot::Sender<()>),
    Stop(oneshot::Sender<()>),
}

/// Opens a session.
type Opening = BoxFuture<'static, Result<Box<dyn DynSession>, String>>;

/// A session ready for a turn, one still to open, or one to replace by a session on
/// another agent.
enum Session {
    Open(Box<dyn DynSession>),
    New(Opening),
    /// The old session, on the pool named, writes its summary and closes; the new one
    /// starts from it.
    Move(Box<dyn DynSession>, String, Opening),
}

/// A session ready for a turn: whether it is new, and the summary it starts from when
/// it replaced one.
struct Ready {
    session: Box<dyn DynSession>,
    fresh: bool,
    moved: Option<String>,
}

impl Session {
    /// `fallback` stands in for a summary the old session could not write. A failure
    /// keeps the summary of a replaced session for the next one.
    async fn ready(
        self,
        fallback: Option<String>,
        stop: &CancellationToken,
        kitchen: &dyn Kitchen,
    ) -> Result<Ready, (String, Option<String>)> {
        match self {
            Self::Open(session) => Ok(Ready {
                session,
                fresh: false,
                moved: None,
            }),
            Self::New(open) => open.await.map_err(|e| (e, None)).map(|session| Ready {
                session,
                fresh: true,
                moved: None,
            }),
            Self::Move(mut old, pool, open) => {
                let summary = ask(&mut old, SUMMARY_PROMPT, stop, (kitchen, &pool))
                    .await
                    .map(|(s, _)| s)
                    .ok()
                    .or(fallback);
                // The summary carries everything on; the old session is not needed.
                let _closed = old.close().await;
                match open.await {
                    Ok(session) => Ok(Ready {
                        session,
                        fresh: true,
                        moved: summary,
                    }),
                    Err(e) => Err((e, summary)),
                }
            }
        }
    }
}

/// How a turn ended, with the session back unless it had to go.
struct Done {
    session: Option<Box<dyn DynSession>>,
    note: Result<String, String>,
    /// The state summary when the session was rotated.
    summary: Option<String>,
}

/// Chef's handle: cheap to clone.
#[derive(Clone)]
pub(crate) struct Chef {
    tx: mpsc::Sender<Command>,
    activity: Activity,
    ready: Arc<std::sync::atomic::AtomicBool>,
}

/// When each running attempt was last heard from: a small leaf value written by
/// [`ChefTap`] for every event and read by the actor (D-030).
#[derive(Clone, Default)]
struct Activity(Arc<Mutex<HashMap<i64, Instant>>>);

impl Activity {
    fn touch(&self, attempt: i64) {
        let mut m = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        m.insert(attempt, Instant::now());
    }

    fn forget(&self, attempt: i64) {
        let mut m = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        m.remove(&attempt);
    }

    fn snapshot(&self) -> HashMap<i64, Instant> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Chef {
    /// Starts the actor.
    pub(crate) fn start(kitchen: Arc<dyn Kitchen>, runtimes: Runtimes, settings: Settings) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE);
        let activity = Activity::default();
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let actor = Actor {
            kitchen,
            runtimes,
            settings,
            activity: activity.clone(),
            ready: Arc::clone(&ready),
            session: None,
            agent: None,
            busy: false,
            pending: BTreeSet::new(),
            said: Vec::new(),
            in_flight: Vec::new(),
            acted: BTreeMap::new(),
            leave: None,
            successor_open: None,
            wait_until: None,
            told_waiting: false,
            failures: 0,
            away: false,
            talked: Vec::new(),
            summary: None,
            tools: BTreeMap::new(),
            attempts: BTreeMap::new(),
            deciding: BTreeMap::new(),
            stalled: BTreeSet::new(),
            user_waits: waits::UserWaits::default(),
            notes: Vec::new(),
            last_turn: None,
            rechecked: None,
            stop: CancellationToken::new(),
            status: Status {
                state: idle(),
                ..Status::default()
            },
        };
        drop(tokio::spawn(actor.run(rx)));
        Self {
            tx,
            activity,
            ready,
        }
    }

    /// Whether requests may be routed to Chef now: it is on and could work last time.
    pub(crate) fn ready(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.ready)
    }

    /// Chef's state.
    pub(crate) async fn status(&self) -> Status {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Command::Status(reply)).await.is_err() {
            return stopped();
        }
        rx.await.unwrap_or_else(|_| stopped())
    }

    /// The `[chef]` values in force; `None` once the actor stopped.
    pub(crate) async fn settings(&self) -> Option<Settings> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Command::Settings(reply)).await.ok()?;
        rx.await.ok()
    }

    /// Replaces the `[chef]` values; returns once the actor holds them.
    pub(crate) async fn configure(&self, settings: Settings) {
        let (reply, rx) = oneshot::channel();
        if self
            .tx
            .send(Command::Configure(settings, reply))
            .await
            .is_ok()
        {
            // A stopped actor has no values to change.
            let _held = rx.await;
        }
    }

    /// Hands Chef what the user said; it starts Chef's next turn, ahead of digests and
    /// heartbeats.
    pub(crate) async fn said(&self, said: crate::chat::Said) {
        // A stopped actor reads no messages; the message stays in the conversation.
        let _sent = self.tx.send(Command::Said(said)).await;
    }

    /// Records the agent Chef nominated as its successor.
    pub(crate) async fn nominate(&self, agent: String, reason: String) {
        // A stopped actor has no successor to keep.
        let _sent = self.tx.send(Command::Nominate(agent, reason)).await;
    }

    /// What the call `key` did earlier in this turn, or in a failed turn this one
    /// retries (#206): such a call is not run twice.
    async fn ran(&self, key: String) -> Option<String> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Command::Ran(key, reply)).await.ok()?;
        rx.await.ok().flatten()
    }

    /// Records a call that ran; it returns once the actor holds it, so the turn cannot
    /// end before.
    async fn acted(&self, key: String, done: String) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Command::Acted(key, done, reply)).await.is_ok() {
            // A stopped actor has no turn left to retry.
            let _held = rx.await;
        }
    }

    /// Ends the session and the actor.
    pub(crate) async fn stop(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Command::Stop(reply)).await.is_ok() {
            // The actor is gone either way once this returns.
            let _stopped = rx.await;
        }
    }
}

fn stopped() -> Status {
    Status {
        state: "stopped".into(),
        ..Status::default()
    }
}

fn idle() -> String {
    "idle".into()
}

/// The engine's events, as Chef sees them.
pub(crate) struct ChefTap(pub(crate) Chef);

impl Sink for ChefTap {
    fn publish(&self, ev: Event) {
        if let Some(a) = ev.attempt {
            if ev.kind == EventKind::AttemptEnded {
                self.0.activity.forget(a);
            } else {
                self.0.activity.touch(a);
            }
        }
        if triggers(&ev) {
            // Full queue: this event only triggered; the next one will.
            let _dropped = self.0.tx.try_send(Command::Event(Box::new(ev)));
        }
    }
}

/// Counts the sessions on each pool for `max_concurrent` (D-064).
pub(crate) struct CapacityTap(pub(crate) Arc<crate::router::QuotaRouter>);

impl Sink for CapacityTap {
    fn publish(&self, ev: Event) {
        match ev.kind {
            EventKind::AttemptStarted => {
                if let (Some(a), Some(agent)) = (ev.attempt, ev.agent.as_deref()) {
                    self.0.attempt_started(&ev.task, a, agent);
                }
            }
            EventKind::AttemptEnded => {
                if let Some(a) = ev.attempt {
                    self.0.attempt_ended(a);
                }
            }
            // #245: a task that ended frees its slots, whatever its attempts reported.
            EventKind::TaskStatus => {
                if ev
                    .status
                    .as_deref()
                    .and_then(|s| s.parse::<TaskStatus>().ok())
                    .is_some_and(StateMachine::is_terminal)
                {
                    self.0.task_ended(&ev.task);
                }
            }
            EventKind::StepStarted
            | EventKind::Agent
            | EventKind::VerifyStarted
            | EventKind::VerifyFinished
            | EventKind::StepFinished
            | EventKind::Notice
            | EventKind::ApprovalRequested
            | EventKind::ApprovalDecided
            | EventKind::ReviewStarted
            | EventKind::ReviewFinished
            | EventKind::CouncilStarted
            | EventKind::CouncilFinished
            | EventKind::ArbitrationStarted
            | EventKind::ArbitrationFinished
            | EventKind::Stagnated
            | EventKind::StepIntegrated
            | EventKind::AuditStarted
            | EventKind::AuditFinished
            | EventKind::ChefAction
            | EventKind::DeferredResumed
            | EventKind::DeferredFinished => {}
        }
    }
}

/// Whether Chef needs to see `ev` itself (the rest only updates activity).
fn triggers(ev: &Event) -> bool {
    match ev.kind {
        EventKind::AttemptStarted
        | EventKind::AttemptEnded
        | EventKind::StepStarted
        | EventKind::StepFinished
        | EventKind::Stagnated
        // Requests and decisions: Chef decides its own (D-046) and tells the user
        // about theirs (#172).
        | EventKind::ApprovalRequested
        | EventKind::ApprovalDecided => true,
        EventKind::Agent => matches!(
            ev.runtime.as_ref().map(|r| &r.body),
            Some(EventBody::ToolCall(_))
        ),
        EventKind::TaskStatus
        | EventKind::VerifyStarted
        | EventKind::VerifyFinished
        | EventKind::Notice
        | EventKind::ReviewStarted
        | EventKind::ReviewFinished
        | EventKind::CouncilStarted
        | EventKind::CouncilFinished
        | EventKind::ArbitrationStarted
        | EventKind::ArbitrationFinished
        | EventKind::StepIntegrated
        | EventKind::AuditStarted
        | EventKind::AuditFinished
        | EventKind::ChefAction
        | EventKind::DeferredResumed
        | EventKind::DeferredFinished => false,
    }
}

/// Whether the user stopped a request Chef allowed (D-068).
fn overruled(a: &openchef_core::Approval) -> bool {
    a.chef
        && a.decided_by == Some(openchef_core::DecidedBy::User)
        && a.answer
            .as_deref()
            .is_some_and(|t| t.starts_with(openchef_engine::service::OVERRULED))
}

struct Actor {
    kitchen: Arc<dyn Kitchen>,
    runtimes: Runtimes,
    settings: Settings,
    activity: Activity,
    ready: Arc<std::sync::atomic::AtomicBool>,
    session: Option<Box<dyn DynSession>>,
    agent: Option<Agent>,
    busy: bool,
    pending: BTreeSet<String>,
    /// What the user said since Chef's last turn, oldest first; handled before anything
    /// else (R7.O1).
    said: Vec<crate::chat::Said>,
    /// The messages of the turn under way: back in `said` if the turn fails, so a
    /// message is never lost to a failed session.
    in_flight: Vec<crate::chat::Said>,
    /// The calls Chef's tools carried out since its last turn that answered, by key, with
    /// what each did: a retried turn hears them and does not run them again (#206).
    acted: BTreeMap<String, String>,
    /// Chef must leave its agent before the next turn, and why (D-062).
    leave: Option<String>,
    /// The successor's session to open for the next turn.
    successor_open: Option<Opening>,
    /// No agent can be Chef until then; messages wait (D-062).
    wait_until: Option<Instant>,
    /// The conversations told that Chef waits, so each hears it once per wait.
    told_waiting: bool,
    /// Failed turns in a row; each doubles the pause before the next (D-062).
    failures: u32,
    /// Chef works away from its home agent (a successor or a ladder step); the
    /// conversations hear when it is back (D-063).
    away: bool,
    /// The conversations the user spoke in lately, newest last: where Chef's own lines
    /// (who took over, when it continues) go.
    talked: Vec<i64>,
    /// The state summary a rotated session starts from.
    summary: Option<String>,
    tools: BTreeMap<String, VecDeque<String>>,
    /// Running attempts: their task, where they belong (`task step N`) and their agent.
    attempts: BTreeMap<i64, (String, String, String)>,
    /// Requests waiting for a decision: their task, agent and expiry. An attempt whose
    /// agent waits for one is not stalled (#206).
    deciding: BTreeMap<i64, (String, String, time::OffsetDateTime)>,
    /// Attempts already reported as stalled; cleared when they speak again.
    stalled: BTreeSet<i64>,
    /// The user's open requests, told in the conversation (#172).
    user_waits: waits::UserWaits,
    /// What Chef should know at its next turn, which they do not start: requests the
    /// user overruled (D-068).
    notes: Vec<String>,
    last_turn: Option<Instant>,
    /// When Chef last checked whether to move to another agent.
    rechecked: Option<Instant>,
    /// Stops the turn under way (the daemon stopping).
    stop: CancellationToken,
    status: Status,
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        let (done_tx, mut done_rx) = mpsc::channel::<Done>(1);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                cmd = rx.recv() => match cmd {
                    Some(Command::Event(ev)) => self.event(&ev),
                    Some(Command::Said(said)) => {
                        self.heard_in(said.conversation);
                        self.said.push(said);
                    }
                    Some(Command::Status(reply)) => drop(reply.send(self.status.clone())),
                    Some(Command::Settings(reply)) => {
                        // The caller may have gone; nothing changed.
                        let _sent = reply.send(self.settings);
                    }
                    Some(Command::Configure(settings, reply)) => {
                        // `recheck` is no `[chef]` key; the actor keeps its own.
                        let recheck = self.settings.recheck;
                        self.settings = Settings { recheck, ..settings };
                        // The caller may have gone; the values are held either way.
                        let _held = reply.send(());
                    }
                    Some(Command::Nominate(agent, reason)) => {
                        self.status.successor = Some((agent, reason));
                    }
                    Some(Command::Ran(key, reply)) => {
                        drop(reply.send(self.acted.get(&key).cloned()));
                    }
                    Some(Command::Acted(key, done, reply)) => {
                        // Only a turn's calls can be repeated by its retry.
                        if self.busy {
                            self.acted.insert(key, done);
                        }
                        // The caller may have gone; the call is recorded either way.
                        let _held = reply.send(());
                    }
                    Some(Command::Stop(reply)) => {
                        self.stop.cancel();
                        if self.busy
                            && let Ok(Some(done)) = tokio::time::timeout(STOP_WAIT, done_rx.recv()).await
                        {
                            self.finished(done);
                        }
                        self.close().await;
                        // Stop's caller may have gone; the actor ends either way.
                        let _replied = reply.send(());
                        return;
                    }
                    None => {
                        self.close().await;
                        return;
                    }
                },
                Some(done) = done_rx.recv() => self.finished(done),
                _ = tick.tick() => self.tick(),
            }
            if !self.busy
                && self.wait_until.is_none_or(|t| Instant::now() >= t)
                && (!self.said.is_empty() || !self.pending.is_empty())
            {
                self.begin(done_tx.clone());
            }
        }
    }

    async fn close(&mut self) {
        if let Some(s) = self.session.take() {
            // Chef keeps no work in its session; a failed close leaves nothing behind.
            let _closed = s.close().await;
        }
    }

    fn event(&mut self, ev: &Event) {
        let place = format!(
            "task {} step {}",
            ev.task,
            ev.step.map_or_else(|| "?".to_owned(), |s| s.to_string())
        );
        match ev.kind {
            EventKind::AttemptStarted => {
                if let Some(a) = ev.attempt {
                    let agent = ev.agent.clone().unwrap_or_default();
                    self.attempts.insert(a, (ev.task.to_string(), place, agent));
                }
            }
            EventKind::AttemptEnded => {
                if let Some(a) = ev.attempt {
                    self.attempts.remove(&a);
                    self.stalled.remove(&a);
                }
            }
            EventKind::StepStarted | EventKind::StepFinished => {
                let what = if ev.kind == EventKind::StepStarted {
                    "started"
                } else {
                    "finished"
                };
                self.want(format!("{place} {what}"));
            }
            EventKind::Stagnated => {
                let why = ev.message.clone().unwrap_or_default();
                self.want(
                    format!("breaker: {place} stagnated {why}")
                        .trim()
                        .to_owned(),
                );
            }
            EventKind::Agent => {
                if let Some(EventBody::ToolCall(call)) = ev.runtime.as_ref().map(|r| &r.body) {
                    let recent = self.tools.entry(ev.task.to_string()).or_default();
                    recent.push_back(one_line(&call.signature));
                    while recent.len() > RECENT_TOOLS {
                        recent.pop_front();
                    }
                }
            }
            EventKind::ApprovalRequested => {
                if let Some(a) = ev.approval.as_ref() {
                    self.user_waits.requested(a, Instant::now());
                    let waits = (a.task_id.to_string(), a.agent.clone(), a.expires_at);
                    self.deciding.insert(a.id, waits);
                }
                if let Some(a) = ev.approval.as_ref().filter(|a| a.chef) {
                    self.want(format!(
                        "request {} waits for your decision: task {} {} {}",
                        a.id,
                        ev.task,
                        a.kind,
                        one_line(&a.summary)
                    ));
                }
            }
            EventKind::ApprovalDecided => {
                if let Some(a) = ev.approval.as_ref() {
                    self.user_waits.decided(a.id);
                    self.deciding.remove(&a.id);
                    if overruled(a) {
                        self.notes.push(format!(
                            "the user overruled your allow of request {}: task {} {}",
                            a.id,
                            ev.task,
                            one_line(&a.summary)
                        ));
                    }
                }
            }
            EventKind::TaskStatus
            | EventKind::VerifyStarted
            | EventKind::VerifyFinished
            | EventKind::Notice
            | EventKind::ReviewStarted
            | EventKind::ReviewFinished
            | EventKind::CouncilStarted
            | EventKind::CouncilFinished
            | EventKind::ArbitrationStarted
            | EventKind::ArbitrationFinished
            | EventKind::StepIntegrated
            | EventKind::AuditStarted
            | EventKind::AuditFinished
            | EventKind::ChefAction
            | EventKind::DeferredResumed
            | EventKind::DeferredFinished => {}
        }
    }

    fn want(&mut self, why: String) {
        self.pending.insert(why);
    }

    /// Stalls and the heartbeat; nothing while no attempt runs.
    fn tick(&mut self) {
        for line in self
            .user_waits
            .due(Instant::now(), time::OffsetDateTime::now_utc())
        {
            self.tell(&line);
        }
        if self.attempts.is_empty() {
            return;
        }
        let now = Instant::now();
        let heard = self.activity.snapshot();
        // An attempt the tap forgot ended, even if its event did not reach the queue.
        self.attempts.retain(|a, _| heard.contains_key(a));
        self.stalled.retain(|a| heard.contains_key(a));
        if self.attempts.is_empty() {
            return;
        }
        // An expired request settles by itself, even if its event was lost.
        let wall = time::OffsetDateTime::now_utc();
        self.deciding.retain(|_, (_, _, until)| *until > wall);
        let mut stalls = Vec::new();
        for (a, (task, place, agent)) in &self.attempts {
            let silent = heard.get(a).map_or(Duration::ZERO, |t| now - *t);
            let waiting = self
                .deciding
                .values()
                .any(|(t, g, _)| t == task && g == agent);
            if silent >= self.settings.stall_after && !waiting {
                if !self.stalled.contains(a) {
                    stalls.push((
                        *a,
                        format!("stall: {place}, attempt {a}, silent {}s", silent.as_secs()),
                    ));
                }
            } else {
                self.stalled.remove(a);
            }
        }
        for (a, why) in stalls {
            self.stalled.insert(a);
            self.pending.insert(why);
        }
        if !self.pending.is_empty() || !self.said.is_empty() || self.busy {
            return;
        }
        let due = self
            .economy()
            .heartbeat(self.settings.heartbeat)
            .is_some_and(|every| self.last_turn.is_none_or(|t| now - t >= every));
        if due {
            self.pending.insert("heartbeat".into());
        }
    }

    /// The economy ladder's step for Chef's pool now (R7.C1b).
    fn economy(&mut self) -> Economy {
        let step = self.agent.as_ref().map_or(Economy::Normal, |a| {
            let (health, free) = self.kitchen.room(&a.pool);
            Economy::of(health, free, self.settings.reserve)
        });
        self.status.economy = step;
        step
    }

    /// Starts a turn on the pending triggers, opening a session first when there is
    /// none (the first turn, or after a rotation or a failure).
    fn begin(&mut self, done: mpsc::Sender<Done>) {
        // The pool of the session Chef may leave now, which its summary uses.
        let before = self
            .agent
            .as_ref()
            .map_or_else(String::new, |a| a.pool.clone());
        if let Some(why) = self.leaving()
            && !self.take_over(&why)
        {
            return;
        }
        let said = std::mem::take(&mut self.said);
        let why: Vec<String> = said
            .iter()
            .map(|m| format!("user message in conversation {}", m.conversation))
            .chain(std::mem::take(&mut self.pending))
            .chain(std::mem::take(&mut self.notes))
            .collect();
        self.last_turn = Some(Instant::now());
        let session = match (self.successor_open.take(), self.session.take()) {
            (Some(open), Some(old)) => Session::Move(old, before, open),
            (Some(open), None) => Session::New(open),
            (None, Some(s)) => match self.move_to() {
                Some((agent, open)) => {
                    self.switch(agent);
                    Session::Move(s, before, open)
                }
                None => Session::Open(s),
            },
            (None, None) => match self.kitchen.agent().and_then(|a| self.opener(a)) {
                Ok((agent, open)) => {
                    self.switch(agent);
                    Session::New(open)
                }
                Err(e) => {
                    // Nothing was told: the messages wait for an agent.
                    self.said = said;
                    self.wait(&e, None);
                    return;
                }
            },
        };
        self.busy = true;
        self.in_flight.clone_from(&said);
        self.status.state = "thinking".into();
        self.status.why.clone_from(&why);
        let tools: Recent = self
            .tools
            .iter()
            .map(|(t, calls)| (t.clone(), calls.iter().cloned().collect()))
            .collect();
        // This digest still shows them; tasks with nothing running are dropped after.
        let attempts = &self.attempts;
        self.tools
            .retain(|t, _| attempts.values().any(|(task, _, _)| task == t));
        self.stop = CancellationToken::new();
        let stop = self.stop.clone();
        let summary = self.summary.take();
        let fallback = self.status.note.clone();
        let ran = already_ran(&self.acted);
        let kitchen = Arc::clone(&self.kitchen);
        let pool = self
            .agent
            .as_ref()
            .map_or_else(String::new, |a| a.pool.clone());
        drop(tokio::spawn(async move {
            let out = match session.ready(fallback, &stop, &*kitchen).await {
                Err((e, moved)) => Done {
                    session: None,
                    note: Err(e),
                    // Kept for the next session, which starts from it.
                    summary: moved.or(summary),
                },
                Ok(r) => {
                    let digest = format!(
                        "{ran}{}{}",
                        user_messages(&said),
                        kitchen.digest(why, tools).await
                    );
                    let text = match (r.fresh, r.moved.or(summary)) {
                        (_, Some(sum)) => format!(
                            "{SYSTEM}\n\nYour state summary before rotation:\n{sum}\n\n{digest}"
                        ),
                        (true, None) => format!("{SYSTEM}\n\n{digest}"),
                        (false, None) => digest,
                    };
                    turn(r.session, &text, &stop, (&*kitchen, &pool)).await
                }
            };
            // The actor outlives its turns; if it stopped, nobody needs the result.
            let _sent = done.send(out).await;
        }));
    }

    /// Why Chef must leave its agent now: its last turn failed, or its pool ran out.
    fn leaving(&mut self) -> Option<String> {
        if let Some(why) = self.leave.take() {
            return Some(why);
        }
        let pool = self.agent.as_ref()?.pool.clone();
        let (health, free) = self.kitchen.room(&pool);
        (health == Health::Exhausted || free <= 0.0).then(|| format!("{pool} ran out of quota"))
    }

    /// Moves Chef to its successor before this turn (D-062): the nominated agent when it
    /// qualifies, else the one with the most quota. The conversations hear who took
    /// over. With nobody left, Chef waits for the first reset and says when.
    fn take_over(&mut self, why: &str) -> bool {
        let leaving = self
            .agent
            .as_ref()
            .map_or_else(String::new, |a| a.pool.clone());
        let preferred = self.status.successor.as_ref().map(|(a, _)| a.clone());
        let next = self
            .kitchen
            .successor(&leaving, preferred.as_deref())
            .and_then(|a| self.opener(a).map_err(|e| (e, None)));
        match next {
            Ok((agent, open)) => {
                let line = format!(
                    "{} ({}) took over as Chef: {why}.",
                    agent.name,
                    agent.model.as_deref().unwrap_or(&agent.runtime)
                );
                if let Some(from) = &self.agent {
                    self.kitchen
                        .moved(ChefMoveKind::Successor, from, &agent, why);
                }
                if self.summary.is_none() {
                    self.summary = self.status.note.clone();
                }
                self.successor_open = Some(open);
                self.switch(agent);
                self.status.successor = None;
                self.away = true;
                self.tell(&line);
                true
            }
            Err((reason, at)) => {
                // Nobody else qualifies: a failed session is opened again on the same
                // agent while its pool has quota; only an empty pool makes Chef wait.
                let own = self.agent.as_ref().map(|a| self.kitchen.room(&a.pool));
                if own.is_some_and(|(h, free)| h != Health::Exhausted && free > 0.0) {
                    return true;
                }
                self.wait(&reason, at);
                false
            }
        }
    }

    /// No agent can be Chef now: messages wait until `at` (or a recheck), and the
    /// conversations hear it once.
    fn wait(&mut self, reason: &str, at: Option<time::OffsetDateTime>) {
        self.status.state = format!("waiting: {reason}");
        self.set_ready(false);
        let now = time::OffsetDateTime::now_utc();
        let delay = at
            .and_then(|t| std::time::Duration::try_from(t - now).ok())
            .unwrap_or(RECHECK);
        self.wait_until = Some(Instant::now() + delay);
        if !self.told_waiting {
            self.told_waiting = true;
            let when = at.map_or_else(
                || "as soon as an agent has quota again".to_owned(),
                |t| {
                    format!(
                        "at {} UTC",
                        t.time().to_string().chars().take(5).collect::<String>()
                    )
                },
            );
            self.tell(&format!(
                "No agent has quota to be Chef right now. I continue {when} and answer then."
            ));
        }
    }

    /// Chef's own line in every conversation spoken in lately.
    fn tell(&self, text: &str) {
        for c in &self.talked {
            self.kitchen.announce(*c, text.to_owned());
        }
    }

    /// Remembers that the user spoke in `conversation`.
    fn heard_in(&mut self, conversation: i64) {
        self.talked.retain(|c| *c != conversation);
        self.talked.push(conversation);
        if self.talked.len() > TALKED {
            self.talked.remove(0);
        }
    }

    /// The agent Chef should move to before this turn, checked at most every
    /// `recheck`: the router's pick for Chef now when it differs from the session's
    /// agent and its pool is above the reserve (R7.C1b). After a quota switch this is
    /// how Chef returns home once the home pool has reset.
    fn move_to(&mut self) -> Option<(Agent, Opening)> {
        let now = Instant::now();
        if self
            .rechecked
            .is_some_and(|t| now - t < self.settings.recheck)
        {
            return None;
        }
        self.rechecked = Some(now);
        let home = self.kitchen.agent().ok()?;
        let agent = self.desired(&home);
        if self.agent.as_ref() == Some(&agent) {
            return None;
        }
        let same_pool = self.agent.as_ref().is_some_and(|a| a.pool == agent.pool);
        let (_, free) = self.kitchen.room(&agent.pool);
        if !same_pool && free <= self.settings.reserve {
            return None;
        }
        let why = format!("{} has {:.0} % left", agent.pool, free * 100.0);
        if agent == home && self.away {
            self.away = false;
            self.tell(&format!("{} is back as Chef.", agent.name));
            if let Some(from) = &self.agent {
                self.kitchen
                    .moved(ChefMoveKind::BackHome, from, &agent, &why);
            }
        } else if agent != home {
            self.away = true;
            if let Some(from) = &self.agent {
                self.kitchen
                    .moved(ChefMoveKind::LadderStep, from, &agent, &why);
            }
        }
        self.opener(agent).ok()
    }

    /// Chef's agent on the economy ladder's current step (D-063): `home` itself, one
    /// effort level lower at the reserve, the next cheaper model of the pool below half
    /// of it (or the lower effort when there is none).
    fn desired(&mut self, home: &Agent) -> Agent {
        let lowered = Agent {
            effort: home.effort.map(openchef_core::Effort::lowered),
            ..home.clone()
        };
        let (health, free) = self.kitchen.room(&home.pool);
        match Economy::of(health, free, self.settings.reserve) {
            Economy::Normal | Economy::SlowHeartbeat | Economy::TriggersOnly => home.clone(),
            Economy::LowerEffort => lowered,
            Economy::CheaperModel => self.kitchen.cheaper(home).unwrap_or(lowered),
        }
    }

    /// Chef works on `agent` from this turn on; the router keeps its pool's reserve.
    fn switch(&mut self, agent: Agent) {
        self.kitchen.chef_pool(Some(agent.pool.clone()));
        self.agent = Some(agent);
        self.status.agent.clone_from(&self.agent);
    }

    /// The future that opens a session for `agent`.
    fn opener(&self, agent: Agent) -> Result<(Agent, Opening), String> {
        let spec = self.kitchen.spec(&agent)?;
        let runtime = self
            .runtimes
            .get(&agent.runtime)
            .cloned()
            .ok_or_else(|| format!("runtime {} is not available", agent.runtime))?;
        let open: Opening =
            Box::pin(async move { runtime.open(spec).await.map_err(|e| e.to_string()) });
        Ok((agent, open))
    }

    /// Whether requests may go to Chef; when not, those waiting for it go to the user.
    fn set_ready(&self, ready: bool) {
        self.ready
            .store(ready, std::sync::atomic::Ordering::Relaxed);
        if !ready {
            self.kitchen.release();
        }
    }

    fn finished(&mut self, done: Done) {
        self.busy = false;
        // A session that answered can take requests; one that failed opening cannot.
        self.set_ready(done.note.is_ok() || done.session.is_some());
        self.session = done.session;
        self.status.turns += 1;
        let delivered = std::mem::take(&mut self.in_flight);
        match done.note {
            Ok(note) => {
                self.status.note = Some(note);
                self.wait_until = None;
                self.told_waiting = false;
                self.failures = 0;
                self.acted.clear();
            }
            Err(e) => {
                self.status.note = Some(format!("turn failed: {e}"));
                // A session failing at once must not spin: 2 s, 4 s, … up to a minute.
                self.failures = self.failures.saturating_add(1);
                let pause = FIRST_RETRY.saturating_mul(1 << self.failures.min(5).saturating_sub(1));
                self.wait_until = Some(Instant::now() + pause.min(RECHECK));
                self.leave = Some(format!("its session failed ({})", one_line(&e)));
                // Older first, then what arrived meanwhile: Chef may answer twice
                // rather than never.
                self.said.splice(0..0, delivered);
            }
        }
        if let Some(s) = done.summary {
            self.status.rotations += 1;
            self.summary = Some(s);
        }
        self.status.state = idle();
    }
}

/// One open task as Chef reads it: never raw output, only what steering needs.
pub(crate) fn task_view(
    d: &openchef_engine::service::Detail,
    tools: &[String],
    merged_into: Option<&str>,
    now: time::OffsetDateTime,
) -> serde_json::Value {
    let t = &d.task;
    let step = d
        .steps
        .iter()
        .find(|s| s.status != openchef_core::StepStatus::Verified)
        .map(|s| format!("{}/{} {}", s.index, d.steps.len(), s.title));
    let running = d
        .attempts
        .iter()
        .filter(|a| a.status == openchef_core::AttemptStatus::Running)
        .map(|a| format!("{} {} on {} ({})", a.role, a.id, a.agent, a.pool))
        .collect::<Vec<_>>();
    let open: Vec<String> = d
        .findings
        .iter()
        .filter(|f| f.status == "open")
        .map(|f| one_line(&format!("[{}] {}", f.severity, f.finding)))
        .collect();
    serde_json::json!({
        "task": t.id.to_string(),
        "started_by": if started_by_chef(&d.chef) { "chef" } else { "user" },
        "workspace": t.workspace.to_string(),
        "status": t.status.to_string(),
        "reason": t.reason,
        "step": step,
        "elapsed_min": (now - t.created_at).whole_minutes(),
        "attempts": d.attempts.len(),
        "running": running,
        "last_tools": tools,
        "open_findings": open,
        "debate_turns": format!("{}/{}", d.debate_turns.0, d.debate_turns.1),
        "plan_approved_by": plan_approved_by(d),
        "merged_into": merged_into,
    })
}

/// Who let a pipeline's plan run (#312): `user` in the plan box or `openchef plan
/// approve`, `chef` through `approve_plan`, `auto` by `--yes` or `[chef] auto_start`.
/// `None` for a run, or a plan still being made or awaiting approval.
fn plan_approved_by(d: &openchef_engine::service::Detail) -> Option<&'static str> {
    let t = &d.task;
    let waiting = matches!(
        t.status,
        TaskStatus::Planning | TaskStatus::AwaitingApproval
    );
    if t.kind != openchef_core::Kind::Pipeline || waiting || d.steps.is_empty() {
        None
    } else if t.plan_approved_by_user {
        Some("user")
    } else if d.chef.iter().any(|c| c.tool == "approve_plan") {
        Some("chef")
    } else {
        Some("auto")
    }
}

/// One pool's quota for the digest.
pub(crate) fn pool_view(p: &openchef_api::PoolQuota) -> serde_json::Value {
    let used: Vec<String> = p
        .state
        .windows
        .iter()
        .map(|w| format!("{} {:.0}%", w.name, w.utilization * 100.0))
        .collect();
    serde_json::json!({ "pool": p.state.pool, "health": p.health.to_string(), "used": used })
}

/// The message Chef reads: why it is asked, then the work, quota and requests.
pub(crate) fn digest(
    why: &[String],
    tasks: &[serde_json::Value],
    pools: &[serde_json::Value],
    pending: &[String],
) -> String {
    let body = serde_json::json!({ "tasks": tasks, "quota": pools, "pending_requests": pending });
    format!("Digest — {}\n{body}", why.join("; "))
}

/// The user's messages, put before the digest: they come first (R7.O1).
fn user_messages(said: &[crate::chat::Said]) -> String {
    if said.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Messages from the user, oldest first. Handle them before anything else and answer each with say.\n",
    );
    for m in said {
        out.push_str("--- conversation ");
        out.push_str(&m.conversation.to_string());
        out.push_str(" (");
        out.push_str(&m.folder);
        out.push_str(")\n");
        let chosen = m.choices.summary();
        if !chosen.is_empty() {
            out.push_str("[the user's choices for work started here: ");
            out.push_str(&chosen);
            out.push_str("]\n");
        }
        out.push_str(&m.text);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// What the failed turns before this one already did, put first (#206).
fn already_ran(acted: &BTreeMap<String, String>) -> String {
    if acted.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Your last turn failed, but these calls already ran and their effects stand; do not repeat them:\n",
    );
    for done in acted.values() {
        out.push_str("- ");
        out.push_str(done);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// One line, at most 120 characters, for the digest.
fn one_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or("");
    line.chars().take(120).collect()
}

/// Sends `text` and waits for the answer; rotates when the context is mostly used.
async fn turn(
    mut session: Box<dyn DynSession>,
    text: &str,
    stop: &CancellationToken,
    meter: Meter<'_>,
) -> Done {
    let answer = ask(&mut session, text, stop, meter).await;
    let (note, used) = match answer {
        Ok(a) => a,
        Err(e) => {
            // A broken session is replaced on the next trigger.
            let _closed = session.close().await;
            return Done {
                session: None,
                note: Err(e),
                summary: None,
            };
        }
    };
    if used < ROTATE_AT {
        return Done {
            session: Some(session),
            note: Ok(note),
            summary: None,
        };
    }
    let summary = ask(
        &mut session,
        "Your context is nearly full. Write the state summary your successor needs: \
         open concerns per task, decisions made and why. At most 20 lines.",
        stop,
        meter,
    )
    .await
    .map_or_else(|_| note.clone(), |(s, _)| s);
    // The summary carries everything on; the old session is not needed.
    let _closed = session.close().await;
    Done {
        session: None,
        note: Ok(note),
        summary: Some(summary),
    }
}

/// Where a session's own use is recorded: the kitchen and the session's pool (#206).
type Meter<'a> = (&'a dyn Kitchen, &'a str);

/// One turn: the final text and the context it used. `stop` cancels it; what the
/// session reports for quota goes to `meter`.
async fn ask(
    session: &mut Box<dyn DynSession>,
    text: &str,
    stop: &CancellationToken,
    (kitchen, pool): Meter<'_>,
) -> Result<(String, u64), String> {
    let cancel = stop.child_token();
    let mut rx = session
        .turn(TurnInput::text(text), cancel.clone())
        .await
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::sleep(TURN_LIMIT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            ev = rx.recv() => match ev.map(|e| { kitchen.metered(pool, &e); e.body }) {
                Some(EventBody::TurnCompleted(r)) => {
                    // The turn's usage adds up every model call; the last call's
                    // prompt is the context, where the CLI reports it.
                    let used = r.context_tokens.unwrap_or(
                        r.usage.input_tokens + r.usage.cache_read_tokens + r.usage.cache_write_tokens,
                    );
                    return Ok((r.final_text.trim().to_owned(), used));
                }
                Some(EventBody::TurnFailed(f)) => return Err(f.message),
                Some(_) => {}
                None => return Err("the session ended mid-turn".into()),
            },
            () = &mut deadline => {
                cancel.cancel();
                return Err(format!("no answer in {}s", TURN_LIMIT.as_secs()));
            }
            () = cancel.cancelled() => return Err("Chef was stopped".into()),
        }
    }
}

/// The prefix of Chef's own tools as agents' CLIs name them.
const CHEF_TOOLS: &str = "mcp__openchef__";

/// Chef's CLI asks before each tool: Chef's own tools run (the daemon checks each
/// call); nothing else does — Chef works from digests, not the file system.
struct NoTools;

impl openchef_runtime::Approver for NoTools {
    fn approve(
        &self,
        req: openchef_runtime::ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<openchef_runtime::Decision, openchef_runtime::ApproverError>>
    {
        let own = req.tool.starts_with(CHEF_TOOLS);
        Box::pin(async move {
            Ok(if own {
                openchef_runtime::Decision::allow()
            } else {
                openchef_runtime::Decision::deny(
                    "Chef works from the digest; use your OpenChef tools",
                )
            })
        })
    }

    fn answer(
        &self,
        _: openchef_runtime::Question,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, openchef_runtime::ApproverError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

/// The daemon's [`Kitchen`]: the router picks Chef's agent; the service and quota
/// fill the digest. The service is connected after it is built (it needs this tap).
pub(crate) struct DaemonKitchen {
    pub(crate) router: Arc<crate::router::QuotaRouter>,
    pub(crate) quota: crate::quota::Quota,
    pub(crate) service: Arc<std::sync::OnceLock<openchef_engine::service::Service>>,
    /// Where Chef's own lines go (who took over, when it continues), once it exists.
    pub(crate) chat: Arc<std::sync::OnceLock<crate::chat::Chat>>,
    /// Chef's working directory and raw log (`<home>/chef`).
    pub(crate) dir: std::path::PathBuf,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) pools: BTreeMap<String, openchef_config::Pool>,
    /// This executable, which serves Chef's tools (`openchef mcp chef`).
    pub(crate) exe: std::path::PathBuf,
    /// The OpenChef home, so the tool server finds this daemon's socket.
    pub(crate) home: std::path::PathBuf,
    /// Chef's tool-only token (D-048).
    pub(crate) token: String,
}

impl Kitchen for DaemonKitchen {
    fn agent(&self) -> Result<Agent, String> {
        self.router.chef().map_err(|e| e.reason)
    }

    fn spec(&self, agent: &Agent) -> Result<SessionSpec, String> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        Ok(SessionSpec {
            dir: self.dir.clone(),
            model: agent.model.clone(),
            effort: agent.effort,
            // Manual: every tool comes to `NoTools`, which lets only Chef's own run.
            mode: openchef_core::PermissionMode::Manual,
            deny_rules: openchef_runtime::INVARIANT_DENY_RULES
                .iter()
                .map(|r| (*r).to_owned())
                .collect(),
            ask_rules: Vec::new(),
            web_access: false,
            env: crate::env::session_env(&self.env, self.pools.get(&agent.pool)),
            approver: Arc::new(NoTools),
            ask_user: Some(openchef_runtime::McpServer {
                name: openchef_api::mcp::SERVER_NAME.to_owned(),
                command: self.exe.clone(),
                args: vec!["mcp".to_owned(), "chef".to_owned()],
                env: vec![
                    (
                        openchef_config::HOME_ENV.to_owned(),
                        self.home.to_string_lossy().into_owned(),
                    ),
                    (openchef_api::CHEF_TOKEN_ENV.to_owned(), self.token.clone()),
                ],
                tool_timeout: None,
            }),
            log_path: Some(self.dir.join("raw.jsonl")),
            on_spawn: None,
            confine: None,
        })
    }

    fn digest(&self, why: Vec<String>, tools: Recent) -> BoxFuture<'static, String> {
        let service = self.service.get().cloned();
        let quota = self.quota.clone();
        let router = Arc::clone(&self.router);
        Box::pin(async move {
            let now = time::OffsetDateTime::now_utc();
            let mut tasks = Vec::new();
            let mut pending = Vec::new();
            if let Some(s) = &service {
                let filter = openchef_store::TaskFilter {
                    active: true,
                    limit: Some(20),
                };
                for t in s.list(filter).await.unwrap_or_default() {
                    if let Ok(d) = s.get(&t.id).await {
                        let calls = tools.get(t.id.as_str()).cloned().unwrap_or_default();
                        tasks.push(task_view(&d, &calls, None, now));
                    }
                }
                let open = openchef_store::ApprovalFilter {
                    pending: true,
                    limit: Some(20),
                    ..openchef_store::ApprovalFilter::default()
                };
                pending = s
                    .approvals(open)
                    .await
                    .unwrap_or_default()
                    .iter()
                    .map(|a| {
                        let whose = if a.chef { "yours" } else { "user's" };
                        one_line(&format!(
                            "{} ({whose}) task {} {}: {}",
                            a.id, a.task_id, a.kind, a.summary
                        ))
                    })
                    .collect();
            }
            let pools = quota.report(false).await.map_or_else(
                |_| Vec::new(),
                |r| {
                    r.pools
                        .iter()
                        .map(|p| {
                            let mut v = pool_view(p);
                            // D-064: what Chef may still start there.
                            v["sessions"] = serde_json::json!(format!(
                                "{}/{}",
                                router.busy(&p.state.pool),
                                router.capacity(&p.state.pool)
                            ));
                            // D-065: how much workers still lean on Chef's own pool.
                            let spare = router.spare_factor(&p.state.pool);
                            if spare < 1.0 {
                                v["spared_for_you"] = serde_json::json!(format!(
                                    "workers weighed down to {:.0} %",
                                    spare * 100.0
                                ));
                            }
                            v
                        })
                        .collect()
                },
            );
            digest(&why, &tasks, &pools, &pending)
        })
    }

    fn chef_pool(&self, pool: Option<String>) {
        self.router.set_chef_pool(pool);
    }

    fn room(&self, pool: &str) -> (Health, f64) {
        self.router.room(pool)
    }

    fn successor(
        &self,
        leaving_pool: &str,
        preferred: Option<&str>,
    ) -> Result<Agent, (String, Option<time::OffsetDateTime>)> {
        self.router
            .chef_successor(leaving_pool, preferred)
            .map_err(|e| (e.reason, e.resume_at))
    }

    fn cheaper(&self, agent: &Agent) -> Option<Agent> {
        self.router.chef_cheaper(agent)
    }

    fn announce(&self, conversation: i64, text: String) {
        let Some(chat) = self.chat.get().cloned() else {
            return;
        };
        drop(tokio::spawn(async move {
            // The line is best effort: a conversation deleted meanwhile has no reader.
            let _said = chat.chef_said(conversation, &text, Vec::new()).await;
        }));
    }

    fn release(&self) {
        if let Some(s) = self.service.get() {
            s.release_chef_all();
        }
    }

    fn metered(&self, pool: &str, ev: &openchef_runtime::Event) {
        // The engine reports its agents' quota failures itself; Chef's are reported here.
        if let EventBody::TurnFailed(f) = &ev.body
            && matches!(
                f.kind,
                openchef_runtime::FailureKind::QuotaExhausted
                    | openchef_runtime::FailureKind::RateLimited
            )
        {
            self.quota.exhausted(pool, f.resets_at);
        }
        self.quota.metered(pool, ev.at, &ev.body);
    }

    fn moved(&self, kind: ChefMoveKind, from: &Agent, to: &Agent, why: &str) {
        let Some(service) = self.service.get().cloned() else {
            return;
        };
        let (from, to, why) = (label(from), label(to), why.to_owned());
        drop(tokio::spawn(async move {
            if let Err(e) = service.chef_moved(kind, &from, &to, &why).await {
                use std::io::Write as _;
                // The daemon log is best effort; the conversations heard the move.
                let _logged = writeln!(std::io::stderr(), "chef: move not recorded: {e}");
            }
        }));
    }
}

/// An agent as a report names it: `name (model, effort)`.
fn label(a: &Agent) -> String {
    let model = a.model.as_deref().unwrap_or(&a.runtime);
    match a.effort {
        Some(e) => format!("{} ({model}, {e})", a.name),
        None => format!("{} ({model})", a.name),
    }
}

/// Delivers every event to several sinks (quota tracking and Chef).
pub(crate) struct Tee(pub(crate) Vec<Arc<dyn Sink>>);

impl Sink for Tee {
    fn publish(&self, ev: Event) {
        if let Some((last, rest)) = self.0.split_last() {
            for s in rest {
                s.publish(ev.clone());
            }
            last.publish(ev);
        }
    }
}

fn to_wire(s: Status) -> openchef_api::ChefWire {
    openchef_api::ChefWire {
        state: s.state,
        agent: s.agent.as_ref().map(|a| a.name.clone()),
        model: s.agent.as_ref().and_then(|a| a.model.clone()),
        effort: s
            .agent
            .as_ref()
            .and_then(|a| a.effort)
            .map(|e| e.to_string()),
        pool: s.agent.as_ref().map(|a| a.pool.clone()),
        turns: s.turns,
        rotations: s.rotations,
        note: s.note,
        why: s.why,
        economy: (s.economy != Economy::Normal).then(|| s.economy.name().to_owned()),
    }
}

/// The longest reason Chef may give, in characters.
const MAX_REASON: usize = 500;

/// Carries out Chef's tool calls after checking them (D-046): every call names a
/// reason, touches one existing task or request, and is recorded on that task. No tool
/// changes permissions, rules, Chef's authority or the debate budget.
#[derive(Clone)]
pub(crate) struct Hands {
    pub(crate) chef: Chef,
    pub(crate) service: Arc<std::sync::OnceLock<openchef_engine::service::Service>>,
    pub(crate) notify: Option<openchef_engine::service::Notify>,
    /// The configured agents' names, which a successor must be one of.
    pub(crate) agents: Vec<String>,
    /// The conversations Chef speaks in (R7.O2); `None` where the daemon serves none.
    pub(crate) chat: Option<crate::chat::Chat>,
    /// `config.toml`, read at each `start_task` for `[sandbox] default` (D-067): the
    /// user's `/sandbox` switch applies to Chef's next task without a restart. `None`
    /// is normal mode.
    pub(crate) config_file: Option<std::path::PathBuf>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Args {
    request: Option<i64>,
    attempt: Option<i64>,
    task: Option<String>,
    plan: Option<String>,
    agent: Option<String>,
    runtime: Option<String>,
    text: Option<String>,
    reason: Option<String>,
    conversation: Option<i64>,
    about: Option<String>,
    consent: Option<i64>,
    prompt: Option<String>,
    kind: Option<String>,
    importance: Option<String>,
    mode: Option<String>,
    /// `add_step`: the new step (an object); `remove_step`: its 1-based number.
    step: Option<serde_json::Value>,
    after: Option<i64>,
}

/// The trimmed text of `field`, 1 to [`MAX_REASON`] characters.
fn text_of(tool: &str, what: &str, field: Option<&str>) -> Result<String, String> {
    let t = field.map_or("", str::trim);
    if t.is_empty() || t.chars().count() > MAX_REASON {
        return Err(format!(
            "{tool} needs a {what} of 1 to {MAX_REASON} characters"
        ));
    }
    Ok(t.to_owned())
}

/// What a call is known by across a failed turn and its retry (#206): the tool and its
/// arguments without the reason, which a retry words anew. `None` for a read.
fn repeat_key(tool: &str, args: &serde_json::Value) -> Option<String> {
    if tool == "task_status" {
        return None;
    }
    let mut args = args.clone();
    if let Some(o) = args.as_object_mut() {
        drop(o.remove("reason"));
    }
    Some(format!("{tool} {args}"))
}

fn task_of(tool: &str, a: &Args) -> Result<openchef_core::TaskId, String> {
    a.task
        .as_deref()
        .ok_or_else(|| format!("{tool} needs a task"))?
        .parse()
        .map_err(|e: openchef_core::Error| e.to_string())
}

type Service = openchef_engine::service::Service;

impl Hands {
    /// Whether new tasks run in the sandbox now (`[sandbox] default`); normal mode when
    /// the file does not load (the daemon reports its problems itself).
    async fn sandbox_mode(&self) -> bool {
        let Some(path) = self.config_file.clone() else {
            return false;
        };
        tokio::task::spawn_blocking(move || {
            openchef_config::Config::load(&path).is_ok_and(|c| c.sandbox.default)
        })
        .await
        .unwrap_or(false)
    }

    /// Runs one tool call; a refusal is a result Chef reads, not an error.
    pub(crate) async fn act(
        &self,
        tool: &str,
        args: serde_json::Value,
    ) -> openchef_api::ChefActResult {
        let key = repeat_key(tool, &args);
        if let Some(key) = &key
            && let Some(done) = self.chef.ran(key.clone()).await
        {
            return openchef_api::ChefActResult {
                text: format!("{done} (done earlier in this turn; not run again)"),
                refused: false,
            };
        }
        let task = args
            .get("task")
            .and_then(serde_json::Value::as_str)
            .and_then(|t| t.parse::<openchef_core::TaskId>().ok());
        match self.run(tool, args).await {
            Ok(text) => {
                if let Some(key) = key {
                    self.chef.acted(key, format!("{tool}: {text}")).await;
                }
                openchef_api::ChefActResult {
                    text,
                    refused: false,
                }
            }
            Err(text) => {
                // A refused call on a task is recorded too (D-046: Chef cannot widen
                // what it may do, and people can see it tried).
                if let (Some(task), Some(s)) = (task, self.service.get()) {
                    let tool: String = tool.chars().take(64).collect();
                    let why: String = format!("refused: {text}")
                        .chars()
                        .take(MAX_REASON)
                        .collect();
                    record(s.chef_action(&task, "chef", &tool, &why).await);
                }
                openchef_api::ChefActResult {
                    text,
                    refused: true,
                }
            }
        }
    }

    async fn run(&self, tool: &str, args: serde_json::Value) -> Result<String, String> {
        let a: Args = serde_json::from_value(args).map_err(|e| format!("{tool}: {e}"))?;
        let s = self
            .service
            .get()
            .cloned()
            .ok_or("the daemon is still starting")?;
        let status = self.chef.status().await;
        let me = status.agent.map_or_else(|| "chef".to_owned(), |a| a.name);
        match tool {
            "approve" | "deny" => decide(&s, &me, tool, &a).await,
            "cancel" => {
                let (id, why) = (
                    task_of(tool, &a)?,
                    text_of(tool, "reason", a.reason.as_deref())?,
                );
                if !chef_started(&s, &id).await? {
                    return Err(format!(
                        "task {id} was started by the user; only the user cancels it: \
                         tell them with say or notify_user"
                    ));
                }
                s.cancel_by(&id, &format!("cancelled by Chef: {why}"))
                    .await
                    .map_err(|e| e.to_string())?;
                record(s.chef_action(&id, &me, tool, &why).await);
                Ok(format!("task {id} cancelled"))
            }
            "edit_plan" => edit_plan(&s, &me, &a).await,
            "add_step" | "remove_step" => change_step(&s, &me, tool, &a).await,
            "message" | "restart" | "reassign" => steer(&s, &me, tool, &a).await,
            "notify_user" => {
                let text = text_of(tool, "text", a.text.as_deref())?;
                let notify = self
                    .notify
                    .as_ref()
                    .ok_or("desktop notifications are unavailable here")?;
                notify("OpenChef — Chef", &text);
                Ok("the user was notified".to_owned())
            }
            "say" => self.say(&s, &me, &a).await,
            "start_task" => {
                let chosen = self
                    .chat
                    .as_ref()
                    .zip(a.conversation)
                    .map_or_default(|(c, id)| c.choices(id));
                let sandbox = self.sandbox_mode().await;
                start_task(&s, &me, &a, sandbox, &self.agents, &chosen).await
            }
            "task_status" => task_status(&s, &a).await,
            "approve_plan" => self.approve_plan(&s, &me, &a).await,
            "merge_task" => self.merge_task(&s, &me, &a).await,
            "nominate_successor" => {
                let why = text_of(tool, "reason", a.reason.as_deref())?;
                let agent = a.agent.clone().ok_or("nominate_successor needs an agent")?;
                if !self.agents.contains(&agent) {
                    return Err(format!("no agent named {agent}"));
                }
                self.chef.nominate(agent.clone(), why).await;
                Ok(format!("{agent} nominated"))
            }
            other => Err(format!("unknown tool {other}")),
        }
    }
}

/// The longest message Chef may say at once: a plan's explanation fits, a dump does not.
const MAX_SAY: usize = 8_000;

impl Hands {
    /// `say`: a message to the user in a conversation, shown to its watchers.
    async fn say(&self, s: &Service, me: &str, a: &Args) -> Result<String, String> {
        let chat = self
            .chat
            .as_ref()
            .ok_or("this daemon serves no conversations")?;
        let conversation = a.conversation.ok_or("say needs a conversation")?;
        let text = a.text.as_deref().map_or("", str::trim);
        if text.is_empty() || text.chars().count() > MAX_SAY {
            return Err(format!("say needs a text of 1 to {MAX_SAY} characters"));
        }
        let about = a
            .about
            .as_deref()
            .map(str::parse::<openchef_core::TaskId>)
            .transpose()
            .map_err(|e| e.to_string())?;
        if let Some(id) = &about {
            s.get(id).await.map_err(|e| e.to_string())?;
        }
        let tasks = about.iter().map(ToString::to_string).collect();
        let msg = chat
            .chef_said(conversation, text, tasks)
            .await
            .map_err(|e| e.to_string())?;
        if let Some(id) = &about {
            let note = format!("said in conversation {conversation}: {}", one_line(text));
            record(s.chef_action(id, me, "say", &note).await);
        }
        Ok(format!("said (message {})", msg.id))
    }
}

impl Hands {
    /// `approve_plan`: the plan goes ahead with the user's recorded yes, or by itself
    /// with `auto_start`.
    async fn approve_plan(&self, s: &Service, me: &str, a: &Args) -> Result<String, String> {
        const TOOL: &str = "approve_plan";
        let id = task_of(TOOL, a)?;
        let why = text_of(TOOL, "reason", a.reason.as_deref())?;
        // `[chef] auto_start` and `merge` come from the actor: `config/reload` changes
        // them. A stopped actor counts as neither (the user's yes is needed).
        let auto_start = self.chef.settings().await.is_some_and(|c| c.auto_start);
        let yes = if auto_start {
            "auto_start".to_owned()
        } else {
            consent(s, &id, a.consent).await?
        };
        s.approve_by_chef(&id).await.map_err(|e| e.to_string())?;
        record(s.chef_action(&id, me, TOOL, &format!("{why}; {yes}")).await);
        Ok(format!("plan of {id} approved ({yes})"))
    }

    /// `merge_task`: a done task with no open blocking finding goes into the user's
    /// branch; a conflict becomes a task that resolves it.
    async fn merge_task(&self, s: &Service, me: &str, a: &Args) -> Result<String, String> {
        const TOOL: &str = "merge_task";
        let id = task_of(TOOL, a)?;
        let why = text_of(TOOL, "reason", a.reason.as_deref())?;
        let detail = s.get(&id).await.map_err(|e| e.to_string())?;
        let blocking: Vec<&str> = detail
            .findings
            .iter()
            .filter(|f| f.status == "open" && matches!(f.severity.as_str(), "blocker" | "major"))
            .map(|f| f.finding.as_str())
            .collect();
        if !blocking.is_empty() {
            return Err(format!(
                "{id} has open review findings: {}; fix them first",
                blocking.join(", ")
            ));
        }
        let merge = self
            .chef
            .settings()
            .await
            .map_or(openchef_config::MergePolicy::Ask, |c| c.merge);
        let yes = match merge {
            openchef_config::MergePolicy::Auto => "merge = auto".to_owned(),
            openchef_config::MergePolicy::Ask => consent(s, &id, a.consent).await?,
        };
        let (merged_task, merged) = s.merge(&id).await.map_err(|e| e.to_string())?;
        let outcome = match merged {
            None => "nothing to merge: the task changed the folder in place".to_owned(),
            Some(
                openchef_engine::service::Merged::FastForward(commit)
                | openchef_engine::service::Merged::Merge(commit),
            ) => {
                format!("merged at {}", commit.chars().take(12).collect::<String>())
            }
            Some(openchef_engine::service::Merged::Conflict(files)) => {
                let fix = s
                    .run(openchef_engine::service::RunRequest {
                        prompt: format!(
                            "Merge branch {} (task {id}) into the current branch and resolve the conflicts in: {}. Keep the intent of both sides.",
                            merged_task.branch.as_deref().unwrap_or_default(),
                            files.join(", ")
                        ),
                        dir: merged_task.repo_root.clone(),
                        ..openchef_engine::service::RunRequest::default()
                    })
                    .await
                    .map_err(|e| format!("{id} conflicts in {}; {e}", files.join(", ")))?;
                record(
                    s.chef_action(&fix.id, me, TOOL, &format!("resolves the conflict of {id}"))
                        .await,
                );
                format!(
                    "conflict in {}; started {} to resolve it",
                    files.join(", "),
                    fix.id
                )
            }
        };
        record(
            s.chef_action(&id, me, TOOL, &format!("{why}; {yes}; {outcome}"))
                .await,
        );
        Ok(outcome)
    }
}

/// How a spent consent is recorded in the task's `chef_action`; [`spent_consent`] reads
/// it back.
const CONSENT_MARK: &str = "the user said (message ";

/// How many of a conversation's latest messages are searched for the presentation a
/// consent answers; an older yes is stale and Chef must present the task again.
const CONSENT_WINDOW: u32 = 200;

/// The user's recorded yes for `task` (D-061): message `consent` must be the user's, in
/// the conversation where Chef last presented the task, and newer than that
/// presentation. It answers one task and one action: the presentation it answers is
/// Chef's last one before it, which must be this task's, and a yes already spent on the
/// task (a plan approval, a merge) does not count again: Chef presents the task anew
/// and the user agrees anew. Returns how it is recorded: the message and its words.
async fn consent(
    s: &Service,
    task: &openchef_core::TaskId,
    consent: Option<i64>,
) -> Result<String, String> {
    let shown = s
        .presented(task)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            format!(
                "present {task} to the user with say(about: {task}) and wait for their answer first"
            )
        })?;
    let id = consent.ok_or("name the user's message that agreed as consent")?;
    let m = s.message(id).await.map_err(|e| e.to_string())?;
    if m.role != openchef_store::Role::User {
        return Err(format!("message {id} is not the user's"));
    }
    if m.conversation != shown.conversation || m.id <= shown.id {
        return Err(format!(
            "message {id} does not answer your presentation of {task} (message {} in conversation {})",
            shown.id, shown.conversation
        ));
    }
    let detail = s.get(task).await.map_err(|e| e.to_string())?;
    if let Some(spent) = spent_consent(&detail.chef)
        && shown.id <= spent
    {
        return Err(format!(
            "the user's yes in message {spent} was already used for {task}; present what you ask for now with say(about: {task}) and wait for a new answer"
        ));
    }
    let (_, recent) = s
        .conversation(shown.conversation, CONSENT_WINDOW)
        .await
        .map_err(|e| e.to_string())?;
    let answered = recent
        .iter()
        .filter(|r| r.role == openchef_store::Role::Chef && !r.tasks.is_empty() && r.id < id)
        .map(|r| r.id)
        .max();
    if answered != Some(shown.id) {
        return Err(format!(
            "message {id} answers another presentation, not yours of {task} (message {}); present {task} again and wait for the user's answer",
            shown.id
        ));
    }
    Ok(format!("{CONSENT_MARK}{id}): \"{}\"", one_line(&m.text)))
}

/// The newest user message already spent as consent on a task, from its recorded
/// `approve_plan` and `merge_task` actions. Text Chef wrote into a reason can only add
/// ids here, which makes the check stricter, never looser.
fn spent_consent(actions: &[openchef_store::ChefActionRow]) -> Option<i64> {
    actions
        .iter()
        .filter(|a| matches!(a.tool.as_str(), "approve_plan" | "merge_task"))
        .flat_map(|a| a.message.split(CONSENT_MARK).skip(1))
        .filter_map(|rest| rest.split(')').next()?.parse::<i64>().ok())
        .max()
}

/// `start_task`: a task in the conversation's project; the service and the router check
/// it as they check the user's, and a refusal goes back to Chef. The user's `chosen`
/// values in that conversation win over Chef's (D-070).
async fn start_task(
    s: &Service,
    me: &str,
    a: &Args,
    sandbox: bool,
    agents: &[String],
    chosen: &crate::chat::Choices,
) -> Result<String, String> {
    const TOOL: &str = "start_task";
    let pipeline = match a.kind.as_deref() {
        Some("run") => false,
        Some("pipeline") => true,
        _ => return Err("start_task: kind must be run or pipeline".to_owned()),
    };
    let agent = chosen
        .agent
        .clone()
        .or_else(|| a.agent.clone().filter(|a| !a.is_empty()));
    if let Some(name) = agent.as_deref().filter(|n| !agents.iter().any(|a| a == n)) {
        return Err(format!(
            "start_task: agent {name:?} is not configured; use one of: {}",
            agents.join(", ")
        ));
    }
    let conversation = a.conversation.ok_or("start_task needs a conversation")?;
    let why = text_of(TOOL, "reason", a.reason.as_deref())?;
    let prompt = a.prompt.as_deref().map_or("", str::trim);
    if prompt.is_empty() {
        return Err("start_task needs a prompt".to_owned());
    }
    let (conv, _) = s
        .conversation(conversation, 0)
        .await
        .map_err(|e| e.to_string())?;
    let mode = parsed("mode", a.mode.as_deref())?;
    let req = openchef_engine::service::RunRequest {
        prompt: prompt.to_owned(),
        dir: conv.folder.clone(),
        agent,
        importance: chosen
            .importance
            .or(parsed("importance", a.importance.as_deref())?),
        // As `/mode`: the user's workspace mode is for pipelines; a run is never team.
        mode: if pipeline { chosen.mode.or(mode) } else { mode },
        permissions: chosen.permissions,
        sandbox,
        ..openchef_engine::service::RunRequest::default()
    };
    let task = if pipeline {
        s.pipeline(req, false).await
    } else {
        s.run(req).await
    }
    .map_err(|e| e.to_string())?;
    let note = format!("for conversation {conversation}: {why}");
    record(s.chef_action(&task.id, me, TOOL, &note).await);
    let mut out = format!(
        "started {} {} in {}",
        task.kind,
        task.id,
        conv.folder.display()
    );
    let summary = chosen.summary();
    if !summary.is_empty() {
        out.push_str(" with the user's choices: ");
        out.push_str(&summary);
    }
    Ok(out)
}

/// `v` parsed, if given.
fn parsed<T>(what: &str, v: Option<&str>) -> Result<Option<T>, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    v.filter(|v| !v.is_empty())
        .map(|v| v.parse().map_err(|e| format!("{what}: {e}")))
        .transpose()
}

/// `task_status`: what a task did so far, without diffs.
async fn task_status(s: &Service, a: &Args) -> Result<String, String> {
    let id = task_of("task_status", a)?;
    let d = s.get(&id).await.map_err(|e| e.to_string())?;
    let steps: Vec<String> = d
        .steps
        .iter()
        .map(|st| format!("{} {} — {}", st.index, st.status, one_line(&st.title)))
        .collect();
    let attempts: Vec<String> = d
        .attempts
        .iter()
        .map(|at| {
            format!(
                "{} {} {} on {}: {}",
                at.id, at.role, at.status, at.agent, at.pool
            )
        })
        .collect();
    let findings: Vec<String> = d
        .findings
        .iter()
        .map(|f| one_line(&format!("[{} {}] {}", f.severity, f.status, f.finding)))
        .collect();
    let files: Vec<String> = s
        .changed_files(&id)
        .await
        .map_err(|e| e.to_string())?
        .iter()
        .map(|f| format!("{} +{} -{}", f.path, f.added, f.removed))
        .collect();
    let merged = s.merged_into(&d.task).await;
    let mut view = task_view(&d, &[], merged.as_deref(), time::OffsetDateTime::now_utc());
    if let Some(o) = view.as_object_mut() {
        drop(o.insert("changed_files".into(), serde_json::json!(files)));
        drop(o.insert("steps".into(), serde_json::json!(steps)));
        drop(o.insert("attempt_list".into(), serde_json::json!(attempts)));
        drop(o.insert("findings".into(), serde_json::json!(findings)));
    }
    Ok(view.to_string())
}

/// A failed record leaves the action done; the daemon log says so.
fn record(r: Result<(), openchef_engine::service::Error>) {
    if let Err(e) = r {
        use std::io::Write as _;
        // The daemon log is best effort.
        let _logged = writeln!(std::io::stderr(), "chef: action not recorded: {e}");
    }
}

/// Chef decided a request the user settled first (D-068): the user's decision stands,
/// and Chef's is recorded as superseded, not refused.
async fn superseded(
    s: &Service,
    me: &str,
    tool: &str,
    id: i64,
    why: &str,
) -> Result<String, String> {
    let a = s.approval(id).await.map_err(|e| e.to_string())?;
    if !a.chef || a.decided_by != Some(openchef_core::DecidedBy::User) {
        return Err(format!("request {id} is not pending"));
    }
    let note = format!("request {id}: {why}; superseded by the user");
    record(s.chef_action(&a.task_id, me, tool, &note).await);
    Ok(format!(
        "request {id} was already {} by the user; their decision stands",
        a.status
    ))
}

/// `approve` / `deny`: only a pending permission request, never a question.
async fn decide(s: &Service, me: &str, tool: &str, a: &Args) -> Result<String, String> {
    let why = text_of(tool, "reason", a.reason.as_deref())?;
    let id = a
        .request
        .ok_or_else(|| format!("{tool} needs a request id"))?;
    let open = openchef_store::ApprovalFilter {
        pending: true,
        ..openchef_store::ApprovalFilter::default()
    };
    let pending = s.approvals(open).await.map_err(|e| e.to_string())?;
    let Some(req) = pending.iter().find(|r| r.id == id) else {
        return superseded(s, me, tool, id, &why).await;
    };
    if req.kind == openchef_core::ApprovalKind::Question {
        return Err(format!("request {id} is a question for the user"));
    }
    if !req.chef {
        return Err(format!("request {id} is the user's to decide"));
    }
    // #246: Chef never refuses the user's own task on its own; the user decides.
    if tool == "deny" && !chef_started(s, &req.task_id).await? {
        s.hand_over(id).await.map_err(|e| e.to_string())?;
        record(
            s.chef_action(
                &req.task_id,
                me,
                tool,
                &format!("request {id}: handed to the user (their task): {why}"),
            )
            .await,
        );
        return Ok(format!(
            "request {id} is on a task the user started: it went to the user to decide"
        ));
    }
    let (status, done) = if tool == "approve" {
        (openchef_core::ApprovalStatus::Allowed, "allowed")
    } else {
        (openchef_core::ApprovalStatus::Denied, "denied")
    };
    let decided = s
        .decide_as(
            id,
            status,
            Some(format!("Chef: {why}")),
            openchef_core::DecidedBy::Chef,
        )
        .await;
    match decided {
        Ok(_) => {}
        Err(e @ openchef_engine::service::Error::Settled { .. }) => {
            // Not the user's: Chef's own decision, held for the user (D-068), is final.
            return superseded(s, me, tool, id, &why)
                .await
                .map_err(|_| e.to_string());
        }
        Err(e) => return Err(e.to_string()),
    }
    record(
        s.chef_action(&req.task_id, me, tool, &format!("request {id}: {why}"))
            .await,
    );
    Ok(format!("request {id} {done}"))
}

/// Whether Chef started `task` with `start_task`; every other task is the user's (#246).
async fn chef_started(s: &Service, task: &openchef_core::TaskId) -> Result<bool, String> {
    let d = s.get(task).await.map_err(|e| e.to_string())?;
    Ok(started_by_chef(&d.chef))
}

/// Whether these recorded Chef actions include the task's `start_task`.
fn started_by_chef(actions: &[openchef_store::ChefActionRow]) -> bool {
    actions.iter().any(|c| c.tool == "start_task")
}

/// `message`, `restart`, `reassign`: an order to a running implementer (R7.C2b).
async fn steer(s: &Service, me: &str, tool: &str, a: &Args) -> Result<String, String> {
    let id = task_of(tool, a)?;
    let attempt = a
        .attempt
        .ok_or_else(|| format!("{tool} needs an attempt"))?;
    let (order, note) = match tool {
        "message" => {
            let text = text_of(tool, "text", a.text.as_deref())?;
            let why = text_of(tool, "reason", a.reason.as_deref())?;
            let note = format!("{text} (reason: {why})");
            (openchef_engine::Order::Message(text), note)
        }
        "restart" => {
            let why = text_of(tool, "reason", a.reason.as_deref())?;
            (openchef_engine::Order::Restart(why.clone()), why)
        }
        _ => {
            let why = text_of(tool, "reason", a.reason.as_deref())?;
            let agent = reassign_to(s, &id, attempt, a).await?;
            let note = format!("to {agent}: {why}");
            (
                openchef_engine::Order::Reassign { agent, reason: why },
                note,
            )
        }
    };
    s.steer(&id, attempt, order)
        .await
        .map_err(|e| e.to_string())?;
    record(
        s.chef_action(&id, me, tool, &format!("attempt {attempt}: {note}"))
            .await,
    );
    Ok(format!("attempt {attempt}: {tool} sent"))
}

/// The agent `reassign` moves the attempt to: the named `agent`, or the router's pick
/// among `runtime`'s agents (D-069); exactly one of the two.
async fn reassign_to(
    s: &Service,
    id: &openchef_core::TaskId,
    attempt: i64,
    a: &Args,
) -> Result<String, String> {
    match (&a.agent, &a.runtime) {
        (Some(agent), None) => Ok(agent.clone()),
        (None, Some(runtime)) => {
            let runtime: openchef_config::Runtime = runtime.parse().map_err(|e| format!("{e}"))?;
            s.route_runtime(id, attempt, runtime.as_str())
                .await
                .map_err(|e| e.to_string())
        }
        _ => Err("reassign needs exactly one of agent or runtime".to_owned()),
    }
}

/// `edit_plan`: the planner's validation applies.
async fn edit_plan(s: &Service, me: &str, a: &Args) -> Result<String, String> {
    let tool = "edit_plan";
    let (id, why) = (
        task_of(tool, a)?,
        text_of(tool, "reason", a.reason.as_deref())?,
    );
    let text = a.plan.as_deref().ok_or("edit_plan needs a plan")?;
    let plan = openchef_engine::plan::parse(None, text)
        .map_err(|problems| format!("the plan is not valid: {}", problems.join("; ")))?;
    let steps = s
        .edit_plan_by_chef(&id, &plan)
        .await
        .map_err(|e| e.to_string())?;
    record(
        s.chef_action(&id, me, tool, &format!("{} steps: {why}", steps.len()))
            .await,
    );
    Ok(format!("task {id}: plan replaced, {} steps", steps.len()))
}

/// `add_step` / `remove_step`: one step of a plan awaiting approval, through
/// `edit_plan`'s consent and validation. A verified step is never removed.
async fn change_step(s: &Service, me: &str, tool: &str, a: &Args) -> Result<String, String> {
    let (id, why) = (
        task_of(tool, a)?,
        text_of(tool, "reason", a.reason.as_deref())?,
    );
    let detail = s.get(&id).await.map_err(|e| e.to_string())?;
    let mut plan = openchef_engine::plan::Plan::from_steps(
        &openchef_engine::service::title(&detail.task.prompt),
        &detail.steps,
    );
    let note = if tool == "add_step" {
        let raw = a.step.clone().ok_or("add_step needs a step")?;
        let step: openchef_engine::plan::PlanStep =
            serde_json::from_value(raw).map_err(|e| format!("the step is not valid: {e}"))?;
        let len = plan.steps.len();
        let at = match a.after {
            None => len,
            Some(after) => usize::try_from(after)
                .ok()
                .filter(|at| *at <= len)
                .ok_or_else(|| format!("no step {after} to add after"))?,
        };
        let title = step.title.trim().to_owned();
        plan.steps.insert(at, step);
        format!("step {} {title:?}", at + 1)
    } else {
        let number = a
            .step
            .as_ref()
            .and_then(serde_json::Value::as_i64)
            .ok_or("remove_step needs a step number")?;
        let pos = usize::try_from(number)
            .ok()
            .and_then(|k| k.checked_sub(1))
            .filter(|k| *k < plan.steps.len())
            .ok_or_else(|| format!("no step {number}"))?;
        if detail
            .steps
            .get(pos)
            .is_some_and(|st| st.verified_commit.is_some())
        {
            return Err(format!("step {number} is verified"));
        }
        let gone = plan.steps.remove(pos);
        format!("step {number} {:?}", gone.title)
    };
    let steps = s
        .edit_plan_by_chef(&id, &plan)
        .await
        .map_err(|e| e.to_string())?;
    record(
        s.chef_action(&id, me, tool, &format!("{note}: {why}"))
            .await,
    );
    Ok(format!("task {id}: {} steps", steps.len()))
}

/// `chef/status`, `chef/set` and `chef/act`.
pub(crate) fn chef_methods(chef: Chef, hands: Hands) -> HashMap<String, crate::Method> {
    use openchef_api::METHOD_CHEF_STATUS;

    use crate::tasks::{decode_required, encode};

    let mut methods: HashMap<String, crate::Method> = HashMap::new();
    let c = chef;
    methods.insert(
        METHOD_CHEF_STATUS.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let c = c.clone();
            Box::pin(async move { encode(&to_wire(c.status().await)) })
        }),
    );
    methods.insert(
        openchef_api::METHOD_CHEF_ACT.into(),
        Arc::new(move |_conn, params, _cancel| {
            let h = hands.clone();
            Box::pin(async move {
                let p: openchef_api::ChefActParams = decode_required(params)?;
                encode(&h.act(&p.tool, p.args).await)
            })
        }),
    );
    methods
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, reason = "tests")]

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use openchef_core::{ChefMoveKind, Effort, TaskId};
    use openchef_engine::{Agent, DynRuntime, Event, EventKind, Runtimes, Sink};
    use openchef_fake::{FakeRuntime, Turn};
    use openchef_quota::Health;
    use openchef_runtime::{BoxFuture, SessionSpec, Usage};

    use tokio_util::sync::CancellationToken;

    use super::{
        Chef, ChefTap, Economy, Kitchen, NoTools, ROTATE_AT, Recent, SUMMARY_PROMPT, Settings,
        Status,
    };

    /// Records every digest's triggers; the digest text names them. The agent the
    /// router would pick and the pools' room can change while Chef runs.
    struct TestKitchen {
        dir: tempfile::TempDir,
        whys: Arc<Mutex<Vec<Vec<String>>>>,
        agent: Arc<Mutex<Agent>>,
        room: Arc<Mutex<(Health, f64)>>,
        pools: Arc<Mutex<Vec<Option<String>>>>,
        /// Who `successor` names, or why nobody (`Err`).
        heir: Arc<Mutex<Result<Agent, String>>>,
        /// Chef's own lines, per conversation.
        told: Arc<Mutex<Vec<(i64, String)>>>,
        /// A pool that ran out, whatever `room` says for the others.
        empty: Arc<Mutex<Option<String>>>,
        /// Chef's moves: kind, from, to.
        moves: Arc<Mutex<Vec<(ChefMoveKind, String, String)>>>,
        /// What Chef's sessions reported for quota tracking, by pool.
        metered: Arc<Mutex<Vec<(String, openchef_runtime::EventBody)>>>,
    }

    fn chef_agent(name: &str, pool: &str) -> Agent {
        Agent {
            name: name.into(),
            runtime: "claude".into(),
            model: Some("opus".into()),
            pool: pool.into(),
            effort: Some(Effort::Medium),
        }
    }

    impl Kitchen for TestKitchen {
        fn agent(&self) -> Result<Agent, String> {
            Ok(self.agent.lock().unwrap().clone())
        }

        fn successor(
            &self,
            leaving_pool: &str,
            _preferred: Option<&str>,
        ) -> Result<Agent, (String, Option<time::OffsetDateTime>)> {
            match self.heir.lock().unwrap().clone() {
                Ok(a) if a.pool != leaving_pool => Ok(a),
                Ok(_) => Err(("only the leaving pool".into(), None)),
                Err(why) => Err((why, None)),
            }
        }

        fn announce(&self, conversation: i64, text: String) {
            self.told.lock().unwrap().push((conversation, text));
        }

        fn moved(&self, kind: ChefMoveKind, from: &Agent, to: &Agent, _why: &str) {
            self.moves
                .lock()
                .unwrap()
                .push((kind, from.name.clone(), to.name.clone()));
        }

        fn cheaper(&self, agent: &Agent) -> Option<Agent> {
            Some(Agent {
                name: "cheap".into(),
                model: Some("sonnet".into()),
                ..agent.clone()
            })
        }

        fn spec(&self, a: &Agent) -> Result<SessionSpec, String> {
            Ok(SessionSpec {
                dir: self.dir.path().to_path_buf(),
                model: a.model.clone(),
                effort: a.effort,
                mode: openchef_core::PermissionMode::Plan,
                deny_rules: Vec::new(),
                ask_rules: Vec::new(),
                web_access: false,
                env: Vec::new(),
                approver: Arc::new(NoTools),
                ask_user: None,
                log_path: None,
                on_spawn: None,
                confine: None,
            })
        }

        fn digest(&self, why: Vec<String>, tools: Recent) -> BoxFuture<'static, String> {
            self.whys.lock().unwrap().push(why.clone());
            Box::pin(async move { format!("DIGEST {} | tools {tools:?}", why.join("; ")) })
        }

        fn chef_pool(&self, pool: Option<String>) {
            self.pools.lock().unwrap().push(pool);
        }

        fn room(&self, pool: &str) -> (Health, f64) {
            if self.empty.lock().unwrap().as_deref() == Some(pool) {
                return (Health::Exhausted, 0.0);
            }
            *self.room.lock().unwrap()
        }

        fn release(&self) {}

        fn metered(&self, pool: &str, ev: &openchef_runtime::Event) {
            self.metered
                .lock()
                .unwrap()
                .push((pool.to_owned(), ev.body.clone()));
        }
    }

    struct Rig {
        chef: Chef,
        fake: FakeRuntime,
        whys: Arc<Mutex<Vec<Vec<String>>>>,
        agent: Arc<Mutex<Agent>>,
        room: Arc<Mutex<(Health, f64)>>,
        pools: Arc<Mutex<Vec<Option<String>>>>,
        heir: Arc<Mutex<Result<Agent, String>>>,
        told: Arc<Mutex<Vec<(i64, String)>>>,
        empty: Arc<Mutex<Option<String>>>,
        moves: Arc<Mutex<Vec<(ChefMoveKind, String, String)>>>,
        metered: Arc<Mutex<Vec<(String, openchef_runtime::EventBody)>>>,
        task: TaskId,
    }

    fn rig(settings: Settings) -> Rig {
        let fake = FakeRuntime::new("claude", []);
        let mut runtimes: Runtimes = std::collections::HashMap::new();
        runtimes.insert(
            "claude".into(),
            Arc::new(fake.clone()) as Arc<dyn DynRuntime>,
        );
        let whys = Arc::new(Mutex::new(Vec::new()));
        let agent = Arc::new(Mutex::new(chef_agent("chef", "claude-max")));
        let room = Arc::new(Mutex::new((Health::Green, 1.0)));
        let pools = Arc::new(Mutex::new(Vec::new()));
        let heir = Arc::new(Mutex::new(Err("no successor configured".to_owned())));
        let told = Arc::new(Mutex::new(Vec::new()));
        let empty = Arc::new(Mutex::new(None));
        let moves = Arc::new(Mutex::new(Vec::new()));
        let metered = Arc::new(Mutex::new(Vec::new()));
        let kitchen = TestKitchen {
            dir: tempfile::tempdir().unwrap(),
            whys: Arc::clone(&whys),
            agent: Arc::clone(&agent),
            room: Arc::clone(&room),
            pools: Arc::clone(&pools),
            heir: Arc::clone(&heir),
            told: Arc::clone(&told),
            empty: Arc::clone(&empty),
            moves: Arc::clone(&moves),
            metered: Arc::clone(&metered),
        };
        Rig {
            chef: Chef::start(Arc::new(kitchen), runtimes, settings),
            fake,
            whys,
            agent,
            room,
            pools,
            heir,
            told,
            empty,
            moves,
            metered,
            task: TaskId::generate().unwrap(),
        }
    }

    fn settings(heartbeat: u64, stall_after: u64) -> Settings {
        Settings {
            heartbeat: Duration::from_secs(heartbeat),
            stall_after: Duration::from_secs(stall_after),
            reserve: 0.15,
            recheck: Duration::ZERO,
            auto_start: false,
            merge: openchef_config::MergePolicy::Auto,
        }
    }

    impl Rig {
        fn publish(&self, kind: EventKind, attempt: Option<i64>) {
            let mut ev = Event::new(&self.task, time::OffsetDateTime::now_utc(), kind);
            ev.step = Some(1);
            ev.attempt = attempt;
            ChefTap(self.chef.clone()).publish(ev);
        }

        async fn until(&self, what: &str, mut ok: impl FnMut(&Status) -> bool) -> Status {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let s = self.chef.status().await;
                if ok(&s) {
                    return s;
                }
                assert!(tokio::time::Instant::now() < deadline, "{what}: {s:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    /// D-046: a step boundary sends one digest; Chef's answer is its note; no turn
    /// follows while nothing runs.
    #[tokio::test(flavor = "multi_thread")]
    async fn step_boundary_digest_and_quiet_when_idle() {
        let r = rig(settings(1, 60));
        r.fake.push([Turn::completed("all fine")]);
        r.publish(EventKind::StepStarted, None);
        let s = r
            .until("one turn", |s| s.turns == 1 && s.state == "idle")
            .await;
        assert_eq!(s.note.as_deref(), Some("all fine"));
        assert_eq!(s.agent.unwrap().name, "chef");
        let sent = r.fake.turns();
        assert!(sent[0].starts_with(super::SYSTEM), "the role comes first");
        assert!(sent[0].contains("step 1 started"), "{}", sent[0]);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(r.chef.status().await.turns, 1, "no heartbeat while idle");
        r.chef.stop().await;
    }

    /// The heartbeat runs only while an attempt runs, at most once per period; a silent
    /// attempt is reported once as stalled.
    #[tokio::test(flavor = "multi_thread")]
    async fn heartbeat_is_bounded_and_stalls_are_reported() {
        let r = rig(settings(2, 1));
        r.fake
            .push((0..10).map(|i| Turn::completed(format!("note {i}"))));
        r.publish(EventKind::AttemptStarted, Some(7));
        r.until("a stall", |_| {
            r.whys
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .any(|w| w.starts_with("stall:"))
        })
        .await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        let whys = r.whys.lock().unwrap().clone();
        let stalls = whys
            .iter()
            .flatten()
            .filter(|w| w.starts_with("stall:"))
            .count();
        assert_eq!(stalls, 1, "reported once: {whys:?}");
        let beats = whys.iter().flatten().filter(|w| *w == "heartbeat").count();
        assert!(beats <= 3, "at most one per 2 s: {whys:?}");
        r.publish(EventKind::AttemptEnded, Some(7));
        let before = r.until("settled", |s| s.state == "idle").await.turns;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(r.chef.status().await.turns, before, "idle again: no turns");
        r.chef.stop().await;
    }

    /// #206: an attempt whose agent waits for a decision is not stalled, however long the
    /// wait; once the request is settled, its silence counts again.
    #[tokio::test(flavor = "multi_thread")]
    async fn waiting_for_a_decision_is_not_a_stall() {
        let r = rig(settings(600, 1));
        r.fake
            .push((0..5).map(|i| Turn::completed(format!("note {i}"))));
        let now = time::OffsetDateTime::now_utc();
        let request = openchef_core::Approval {
            id: 1,
            task_id: r.task.clone(),
            agent: "opus".into(),
            kind: openchef_core::ApprovalKind::Command,
            status: openchef_core::ApprovalStatus::Pending,
            tool: Some("Bash".into()),
            summary: "cargo test".into(),
            options: Vec::new(),
            answer: None,
            decided_by: None,
            chef: false,
            resumed: false,
            created_at: now,
            expires_at: now + time::Duration::hours(1),
            decided_at: None,
            held_until: None,
        };
        let publish = |kind: EventKind, attempt: Option<i64>| {
            let mut ev = Event::new(&r.task, time::OffsetDateTime::now_utc(), kind);
            ev.step = Some(1);
            ev.attempt = attempt;
            ev.agent = Some("opus".into());
            if attempt.is_none() {
                ev.approval = Some(request.clone());
            }
            ChefTap(r.chef.clone()).publish(ev);
        };
        let stalls = || {
            r.whys
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .filter(|w| w.starts_with("stall:"))
                .count()
        };
        publish(EventKind::AttemptStarted, Some(7));
        publish(EventKind::ApprovalRequested, None);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(stalls(), 0, "{:?}", r.whys.lock().unwrap());
        publish(EventKind::ApprovalDecided, None);
        r.until("a stall after the decision", |_| stalls() == 1)
            .await;
        r.chef.stop().await;
    }

    /// D-062: when Chef's pool runs out it moves to the successor before the next turn,
    /// and the conversation hears who took over.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_empty_pool_hands_chef_to_its_successor() {
        let r = rig(settings(60, 60));
        // The middle turn is the old session's summary as Chef moves.
        r.fake.push([
            Turn::completed("first"),
            Turn::completed("summary"),
            Turn::completed("second"),
        ]);
        let said = |text: &str| crate::chat::Said {
            conversation: 7,
            folder: "/p".into(),
            text: text.into(),
            choices: crate::chat::Choices::default(),
        };
        r.chef.said(said("hello")).await;
        r.until("first turn", |s| s.turns == 1).await;
        *r.heir.lock().unwrap() = Ok(chef_agent("gem", "gemini"));
        *r.empty.lock().unwrap() = Some("claude-max".into());
        r.chef.said(said("still there?")).await;
        let s = r.until("second turn", |s| s.turns == 2).await;
        assert_eq!(s.agent.unwrap().name, "gem");
        let told = r.told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].0, 7);
        assert!(
            told[0]
                .1
                .starts_with("gem (opus) took over as Chef: claude-max ran out"),
            "{told:?}"
        );
        // #167: the move is recorded for the reports too.
        assert_eq!(
            *r.moves.lock().unwrap(),
            [(ChefMoveKind::Successor, "chef".into(), "gem".into())]
        );
        r.chef.stop().await;
    }

    /// D-062: a session that fails at once is retried with a growing pause, never in a
    /// tight loop.
    #[tokio::test(flavor = "multi_thread")]
    async fn failing_turns_back_off() {
        let r = rig(settings(60, 60));
        r.chef
            .said(crate::chat::Said {
                conversation: 1,
                folder: "/p".into(),
                text: "hi".into(),
                choices: crate::chat::Choices::default(),
            })
            .await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        let turns = r.chef.status().await.turns;
        assert!(
            (1..=3).contains(&turns),
            "2 s then 4 s apart, not a spin: {turns}"
        );
        r.chef.stop().await;
    }

    /// D-063: down the ladder Chef thinks one level lower, then moves to a cheaper
    /// model of its pool; when the pool recovers it is back home and says so.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_ladder_lowers_effort_then_model_and_comes_back() {
        let r = rig(settings(600, 600));
        r.fake
            .push((0..12).map(|i| Turn::completed(format!("t{i}"))));
        let say = |text: &str| crate::chat::Said {
            conversation: 4,
            folder: "/p".into(),
            text: text.into(),
            choices: crate::chat::Choices::default(),
        };
        let agent_after = async |text: &str, turns: u32| {
            r.chef.said(say(text)).await;
            r.until(text, |s| s.turns >= turns && s.state == "idle")
                .await
                .agent
                .unwrap()
        };
        let home = agent_after("one", 1).await;
        assert_eq!(
            (home.name.as_str(), home.effort),
            ("chef", Some(Effort::Medium))
        );
        *r.room.lock().unwrap() = (Health::Green, 0.10);
        let low = agent_after("two", 2).await;
        assert_eq!((low.name.as_str(), low.effort), ("chef", Some(Effort::Low)));
        *r.room.lock().unwrap() = (Health::Green, 0.05);
        let cheap = agent_after("three", 3).await;
        assert_eq!(cheap.name, "cheap");
        *r.room.lock().unwrap() = (Health::Green, 0.9);
        let back = agent_after("four", 4).await;
        assert_eq!(
            (back.name.as_str(), back.effort),
            ("chef", Some(Effort::Medium))
        );
        let told = r.told.lock().unwrap().clone();
        assert_eq!(told, [(4, "chef is back as Chef.".to_owned())]);
        // #167: each step down and the way back are recorded for the reports.
        let kinds: Vec<(ChefMoveKind, String)> = r
            .moves
            .lock()
            .unwrap()
            .iter()
            .map(|(k, _, to)| (*k, to.clone()))
            .collect();
        assert_eq!(
            kinds,
            [
                (ChefMoveKind::LadderStep, "chef".into()),
                (ChefMoveKind::LadderStep, "cheap".into()),
                (ChefMoveKind::BackHome, "chef".into()),
            ]
        );
        r.chef.stop().await;
    }

    /// D-062: with every pool empty Chef waits, says so once, and keeps the message.
    #[tokio::test(flavor = "multi_thread")]
    async fn with_no_agent_left_chef_waits_and_says_so() {
        let r = rig(settings(60, 60));
        r.fake.push([Turn::completed("first")]);
        let said = |text: &str| crate::chat::Said {
            conversation: 9,
            folder: "/p".into(),
            text: text.into(),
            choices: crate::chat::Choices::default(),
        };
        r.chef.said(said("hello")).await;
        r.until("first turn", |s| s.turns == 1).await;
        *r.empty.lock().unwrap() = Some("claude-max".into());
        r.chef.said(said("are you there?")).await;
        r.chef.said(said("hello?")).await;
        let s = r.until("waiting", |s| s.state.starts_with("waiting")).await;
        assert_eq!(s.turns, 1, "no turn on an empty pool");
        tokio::time::sleep(Duration::from_secs(2)).await;
        let told = r.told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "said once: {told:?}");
        assert!(told[0].1.starts_with("No agent has quota"), "{told:?}");
        r.chef.stop().await;
    }

    /// R7.O3: a message whose turn fails is not lost; the next turn has it again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_turn_keeps_the_users_message() {
        let r = rig(settings(60, 60));
        r.fake.push([
            Turn {
                fail: Some(openchef_runtime::Failure::new(
                    openchef_runtime::FailureKind::Crashed,
                    "boom",
                )),
                ..Turn::default()
            },
            Turn::completed("answered"),
        ]);
        r.chef
            .said(crate::chat::Said {
                conversation: 5,
                folder: "/p/app".into(),
                text: "fix the login".into(),
                choices: crate::chat::Choices::default(),
            })
            .await;
        r.until("answered after the failure", |s| {
            s.note.as_deref() == Some("answered")
        })
        .await;
        let with_message = r
            .fake
            .turns()
            .iter()
            .filter(|t| t.contains("fix the login"))
            .count();
        assert_eq!(with_message, 2, "the failed turn's message came again");
        r.chef.stop().await;
    }

    /// #206: Chef's own turns reach quota tracking on its pool: the stream's quota
    /// signals, a turn's cost and a quota failure.
    #[tokio::test(flavor = "multi_thread")]
    async fn chefs_own_turns_reach_quota_tracking() {
        use openchef_runtime::{EventBody, Failure, FailureKind, QuotaSignal};
        let r = rig(settings(60, 60));
        let signal = QuotaSignal {
            windows: Vec::new(),
            exhausted: false,
        };
        r.fake.push([
            Turn {
                events: vec![EventBody::Quota(signal.clone())],
                usage: Usage {
                    cost_usd: Some(0.25),
                    ..Usage::default()
                },
                ..Turn::completed("one")
            },
            Turn {
                fail: Some(Failure::new(FailureKind::RateLimited, "slow down")),
                ..Turn::default()
            },
        ]);
        let said = |text: &str| crate::chat::Said {
            conversation: 2,
            folder: "/p".into(),
            text: text.into(),
            choices: crate::chat::Choices::default(),
        };
        r.chef.said(said("hi")).await;
        r.until("first turn", |s| s.turns == 1).await;
        r.chef.said(said("again")).await;
        r.until("second turn", |s| s.turns >= 2).await;
        let metered = r.metered.lock().unwrap().clone();
        assert!(metered.len() >= 3, "{metered:?}");
        assert!(
            metered.iter().all(|(pool, _)| pool == "claude-max"),
            "{metered:?}"
        );
        assert_eq!(metered[0].1, EventBody::Quota(signal));
        assert!(
            matches!(&metered[1].1, EventBody::TurnCompleted(t) if t.usage.cost_usd == Some(0.25)),
            "{metered:?}"
        );
        assert!(
            matches!(&metered[2].1, EventBody::TurnFailed(f) if f.kind == FailureKind::RateLimited),
            "{metered:?}"
        );
        r.chef.stop().await;
    }

    /// R7.O1: what the user says starts a turn on its own, comes before the digest and
    /// is the first reason; a message said while Chef is busy waits for the next turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_message_starts_a_turn_and_comes_first() {
        let r = rig(settings(60, 60));
        r.fake
            .push([Turn::completed("on it"), Turn::completed("and that")]);
        r.publish(EventKind::StepStarted, None);
        r.chef
            .said(crate::chat::Said {
                conversation: 3,
                folder: "/p/app".into(),
                text: "add a dark mode".into(),
                choices: crate::chat::Choices::default(),
            })
            .await;
        r.until("the message handled", |s| {
            s.state == "idle" && r.fake.turns().iter().any(|t| t.contains("add a dark mode"))
        })
        .await;
        let sent = r.fake.turns();
        let turn = sent.iter().find(|t| t.contains("add a dark mode")).unwrap();
        let (before, _) = turn.split_once("DIGEST").unwrap();
        assert!(
            before.contains("--- conversation 3 (/p/app)\nadd a dark mode"),
            "the message comes before the digest: {turn}"
        );
        let whys = r.whys.lock().unwrap().clone();
        let why = whys
            .iter()
            .find(|w| w.iter().any(|x| x.starts_with("user message")))
            .unwrap();
        assert_eq!(why[0], "user message in conversation 3", "{why:?}");
        r.chef.stop().await;
    }

    /// Past 70 % of the context Chef writes a summary; the next session starts from it.
    #[tokio::test(flavor = "multi_thread")]
    async fn rotation_carries_the_summary() {
        let r = rig(settings(60, 60));
        r.fake.push([
            Turn {
                text: "busy".into(),
                usage: Usage {
                    input_tokens: ROTATE_AT,
                    ..Usage::default()
                },
                ..Turn::default()
            },
            Turn::completed("SUMMARY: task x loops on tests"),
            Turn::completed("fresh"),
        ]);
        r.publish(EventKind::StepStarted, None);
        r.until("rotated", |s| s.rotations == 1 && s.state == "idle")
            .await;
        r.publish(EventKind::StepFinished, None);
        let s = r
            .until("next turn", |s| s.turns == 2 && s.state == "idle")
            .await;
        assert_eq!(s.note.as_deref(), Some("fresh"));
        let sent = r.fake.turns();
        assert!(sent[1].contains("state summary"), "{}", sent[1]);
        assert!(
            sent[2].starts_with(super::SYSTEM) && sent[2].contains("task x loops on tests"),
            "a new session starts from the summary: {}",
            sent[2]
        );
        r.chef.stop().await;
    }

    /// R7.C1b: Chef tells the router its pool when it opens a session.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_reports_its_pool() {
        let r = rig(settings(60, 60));
        r.fake.push([Turn::completed("ok")]);
        assert!(r.pools.lock().unwrap().is_empty(), "no session, no reserve");
        r.publish(EventKind::StepStarted, None);
        r.until("one turn", |s| s.turns == 1).await;
        assert_eq!(*r.pools.lock().unwrap(), [Some("claude-max".to_owned())]);
        r.chef.stop().await;
    }

    /// R7.C1b economy ladder: a yellow pool slows the heartbeat down, a pool at the
    /// reserve stops it (triggers only), and recovery brings it back.
    #[tokio::test(flavor = "multi_thread")]
    async fn economy_ladder_slows_then_stops_the_heartbeat() {
        let r = rig(settings(1, 600));
        r.fake
            .push((0..40).map(|i| Turn::completed(format!("note {i}"))));
        r.publish(EventKind::AttemptStarted, Some(7));
        r.until("a first heartbeat", |s| s.turns >= 1).await;
        let beats = || {
            r.whys
                .lock()
                .unwrap()
                .iter()
                .flatten()
                .filter(|w| *w == "heartbeat")
                .count()
        };

        *r.room.lock().unwrap() = (Health::Yellow, 0.5);
        r.until("slow heartbeat", |s| {
            s.economy == Economy::SlowHeartbeat && s.state == "idle"
        })
        .await;
        let before = beats();
        tokio::time::sleep(Duration::from_secs(4)).await;
        let slow = beats() - before;
        assert!(slow <= 2, "at most one per 3 s, not one per second: {slow}");
        let wire = super::to_wire(r.chef.status().await);
        assert_eq!(wire.economy.as_deref(), Some("slow heartbeat"));

        *r.room.lock().unwrap() = (Health::Green, 0.10);
        r.until("lower effort", |s| {
            s.economy == Economy::LowerEffort && s.state == "idle"
        })
        .await;
        let before = beats();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(beats(), before, "no heartbeat at the reserve");

        *r.room.lock().unwrap() = (Health::Green, 0.9);
        r.until("the ladder unwinds", |s| s.economy == Economy::Normal)
            .await;
        let back = beats();
        r.until("heartbeat again", |_| beats() > back).await;
        r.chef.stop().await;
    }

    /// R7.C1b: once the router picks another agent for Chef (its home agent after a
    /// reset) and that pool is above the reserve, Chef writes its summary and the next
    /// session starts from it on that agent; below the reserve it stays where it is.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_returns_home_with_its_summary() {
        let r = rig(settings(60, 60));
        *r.agent.lock().unwrap() = chef_agent("away", "chatgpt");
        r.fake.push([
            Turn::completed("first"),
            Turn::completed("second"),
            Turn::completed("SUMMARY: task x waits for its review"),
            Turn::completed("home again"),
        ]);
        r.publish(EventKind::StepStarted, None);
        r.until("on the way", |s| s.turns == 1 && s.state == "idle")
            .await;

        *r.agent.lock().unwrap() = chef_agent("home", "claude-max");
        *r.room.lock().unwrap() = (Health::Green, 0.10);
        r.publish(EventKind::StepFinished, None);
        let s = r
            .until("stays away", |s| s.turns == 2 && s.state == "idle")
            .await;
        assert_eq!(
            s.agent.unwrap().name,
            "away",
            "home is still at the reserve"
        );

        *r.room.lock().unwrap() = (Health::Green, 0.9);
        r.publish(EventKind::StepStarted, None);
        let s = r.until("home", |s| s.turns == 3 && s.state == "idle").await;
        assert_eq!(s.agent.unwrap().name, "home");
        assert_eq!(s.note.as_deref(), Some("home again"));
        let sent = r.fake.turns();
        assert!(
            !sent[1].starts_with(super::SYSTEM),
            "same session: {}",
            sent[1]
        );
        assert_eq!(sent[2], SUMMARY_PROMPT);
        assert!(
            sent[3].starts_with(super::SYSTEM) && sent[3].contains("task x waits for its review"),
            "the home session starts from the summary: {}",
            sent[3]
        );
        assert_eq!(
            *r.pools.lock().unwrap(),
            [Some("chatgpt".to_owned()), Some("claude-max".to_owned())]
        );
        r.chef.stop().await;
    }

    /// A digest names its triggers and each task's step, time and last tools; never raw
    /// output.
    #[test]
    fn digest_is_compact() {
        let now = time::OffsetDateTime::UNIX_EPOCH + Duration::from_secs(600);
        let t = crate::policy::tests::test_task(
            std::path::Path::new("/w"),
            openchef_core::PermissionMode::Manual,
        );
        let step = openchef_core::Step {
            task_id: t.id.clone(),
            index: 1,
            title: "Add login".into(),
            prompt: "a very long prompt".into(),
            files: Vec::new(),
            verify: None,
            importance: openchef_core::Importance::Normal,
            status: openchef_core::StepStatus::Running,
            retries: 0,
            verified_commit: None,
            updated_at: now,
        };
        let d = openchef_engine::service::Detail {
            task: t.clone(),
            steps: vec![step],
            attempts: Vec::new(),
            findings: Vec::new(),
            debate_turns: (2, 12),
            driving: true,
            chef: Vec::new(),
        };
        let view = super::task_view(&d, &["Bash:cargo test".into()], None, now);
        assert_eq!(view["step"], "1/1 Add login");
        assert_eq!(view["elapsed_min"], 10);
        assert_eq!(view["last_tools"][0], "Bash:cargo test");
        let text = super::digest(&["stall: x".into()], &[view], &[], &[]);
        assert!(text.starts_with("Digest — stall: x\n"), "{text}");
        assert!(text.contains(t.id.as_str()) && !text.contains("a very long prompt"));
    }

    /// #312: the view says who let a plan run and where a done task was merged.
    #[test]
    fn task_view_names_the_plan_approver_and_the_merge() {
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let mut t = crate::policy::tests::test_task(
            std::path::Path::new("/w"),
            openchef_core::PermissionMode::Manual,
        );
        t.kind = openchef_core::Kind::Pipeline;
        t.status = openchef_core::TaskStatus::Running;
        let step = openchef_core::Step {
            task_id: t.id.clone(),
            index: 1,
            title: "s".into(),
            prompt: "p".into(),
            files: Vec::new(),
            verify: None,
            importance: openchef_core::Importance::Normal,
            status: openchef_core::StepStatus::Running,
            retries: 0,
            verified_commit: None,
            updated_at: now,
        };
        let mut d = openchef_engine::service::Detail {
            task: t,
            steps: vec![step],
            attempts: Vec::new(),
            findings: Vec::new(),
            debate_turns: (0, 0),
            driving: false,
            chef: Vec::new(),
        };
        let by = |d: &openchef_engine::service::Detail| {
            super::task_view(d, &[], None, now)["plan_approved_by"].clone()
        };
        assert_eq!(by(&d), "auto");
        d.chef.push(openchef_store::ChefActionRow {
            at: now,
            agent: "opus".into(),
            tool: "approve_plan".into(),
            message: "ok".into(),
        });
        assert_eq!(by(&d), "chef");
        d.task.plan_approved_by_user = true;
        assert_eq!(by(&d), "user");
        d.task.status = openchef_core::TaskStatus::AwaitingApproval;
        assert_eq!(by(&d), serde_json::Value::Null, "not approved yet");
        let view = super::task_view(&d, &[], Some("main"), now);
        assert_eq!(view["merged_into"], "main");
    }

    /// A service over a fake agent whose turns hang, so a task stays running.
    pub(crate) async fn service(
        dir: &std::path::Path,
    ) -> (openchef_engine::service::Service, FakeRuntime) {
        let store = openchef_store::Store::open(&dir.join("state.db"))
            .await
            .unwrap();
        let fake = FakeRuntime::new("claude", []);
        let mut runtimes: Runtimes = std::collections::HashMap::new();
        runtimes.insert(
            "claude".into(),
            Arc::new(fake.clone()) as Arc<dyn DynRuntime>,
        );
        let router = Arc::new(openchef_engine::Ordered {
            agents: vec![Agent {
                name: "opus".into(),
                runtime: "claude".into(),
                model: None,
                pool: "claude-max".into(),
                effort: None,
            }],
            cooldown: None,
        });
        let spec_dir = dir.to_path_buf();
        let spec_for: openchef_engine::SpecFor = Arc::new(move |_, _, _, _| {
            Ok(SessionSpec {
                dir: spec_dir.clone(),
                model: None,
                effort: None,
                mode: openchef_core::PermissionMode::Manual,
                deny_rules: Vec::new(),
                ask_rules: Vec::new(),
                web_access: false,
                env: Vec::new(),
                approver: Arc::new(NoTools),
                ask_user: None,
                log_path: None,
                on_spawn: None,
                confine: None,
            })
        });
        let cfg =
            openchef_engine::Config::new(store, runtimes, router, spec_for, &dir.join("home"));
        let s = openchef_engine::service::Service::new(openchef_engine::service::Deps {
            engine: cfg,
            event_dir: dir.join("events"),
            default_permissions: None,
            on_fail: None,
            approval_timeout: None,
            chef_window: Some(Duration::from_secs(2)),
            notify: None,
            tap: None,
            sandbox_check: None,
        })
        .unwrap();
        s.start().await.unwrap();
        (s, fake)
    }

    /// A running folder task, Chef's hands on its service, and helpers to raise
    /// requests.
    struct Desk {
        dir: tempfile::TempDir,
        s: openchef_engine::service::Service,
        task: openchef_core::Task,
        hands: super::Hands,
        rig: Rig,
        fake: FakeRuntime,
    }

    impl Desk {
        async fn open() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let folder = dir.path().join("work");
            std::fs::create_dir_all(&folder).unwrap();
            let (s, fake) = service(dir.path()).await;
            fake.push([Turn {
                hang: true,
                ..Turn::default()
            }]);
            let task = s
                .run(openchef_engine::service::RunRequest {
                    prompt: "do it".into(),
                    dir: folder,
                    ..openchef_engine::service::RunRequest::default()
                })
                .await
                .unwrap();
            let rig = rig(settings(60, 60));
            let hands = super::Hands {
                chef: rig.chef.clone(),
                service: Arc::new(std::sync::OnceLock::from(s.clone())),
                notify: None,
                agents: vec!["opus".into(), "gpt".into()],
                chat: Some(crate::chat::Chat::new(s.clone())),
                config_file: None,
            };
            Self {
                dir,
                s,
                task,
                hands,
                rig,
                fake,
            }
        }

        /// Raises a request as an agent would; it resolves when someone decides.
        async fn ask(
            &self,
            kind: openchef_core::ApprovalKind,
            chef: bool,
        ) -> (i64, tokio::task::JoinHandle<openchef_core::Approval>) {
            let (s, req) = (
                self.s.clone(),
                openchef_engine::service::AskRequest {
                    task: self.task.id.clone(),
                    agent: "opus".into(),
                    kind,
                    tool: Some("Bash".into()),
                    summary: "cargo test".into(),
                    options: Vec::new(),
                    raw: None,
                    chef,
                },
            );
            let asked =
                tokio::spawn(async move { s.ask(req, &CancellationToken::new()).await.unwrap() });
            let f = openchef_store::ApprovalFilter {
                pending: true,
                ..openchef_store::ApprovalFilter::default()
            };
            for _ in 0..500 {
                if let Some(a) = self.s.approvals(f.clone()).await.unwrap().last() {
                    return (a.id, asked);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("no pending request");
        }

        async fn step_titles(&self, id: &TaskId) -> Vec<String> {
            let steps = self.s.get(id).await.unwrap().steps;
            steps.into_iter().map(|s| s.title).collect()
        }

        /// A pipeline task in another folder, awaiting approval of `steps`.
        async fn planned(&self, steps: Vec<serde_json::Value>) -> TaskId {
            let plan = serde_json::json!({"title": "Build it", "steps": steps});
            self.fake.push([Turn::completed(format!(
                "```json
{plan}
```"
            ))]);
            // Another folder: the Desk's own task is working in its folder.
            let folder = self.dir.path().join("plans");
            std::fs::create_dir_all(&folder).unwrap();
            let request = openchef_engine::service::RunRequest {
                prompt: "plan it".into(),
                dir: folder,
                ..openchef_engine::service::RunRequest::default()
            };
            let id = self.s.pipeline(request, false).await.unwrap().id;
            for _ in 0..500 {
                let t = self.s.get(&id).await.unwrap().task;
                if t.status == openchef_core::TaskStatus::AwaitingApproval {
                    return id;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the plan never waited for approval");
        }

        /// Chef's actions recorded on the task, as `tool: message`.
        /// The task's running attempt, once it has one.
        async fn running_attempt(&self) -> i64 {
            for _ in 0..500 {
                let running = self
                    .s
                    .get(&self.task.id)
                    .await
                    .unwrap()
                    .attempts
                    .iter()
                    .find(|a| a.status == openchef_core::AttemptStatus::Running)
                    .map(|a| a.id);
                if let Some(a) = running {
                    return a;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("no running attempt");
        }

        /// Records Chef's `start_task` for the desk's task: it becomes Chef's (#246).
        async fn chef_started(&self) {
            self.s
                .chef_action(
                    &self.task.id,
                    "opus",
                    "start_task",
                    "for conversation 1: test",
                )
                .await
                .unwrap();
        }

        async fn actions(&self) -> Vec<String> {
            let (past, sub) = self.s.watch(&self.task.id, true).await.unwrap();
            self.s.unwatch(&sub);
            past.iter()
                .filter(|e| e.kind == EventKind::ChefAction)
                .map(|e| {
                    format!(
                        "{}: {}",
                        e.status.clone().unwrap_or_default(),
                        e.message.clone().unwrap_or_default()
                    )
                })
                .collect()
        }

        async fn close(self) {
            self.rig.chef.stop().await;
            self.s.stop(Duration::from_secs(10)).await.unwrap();
        }
    }

    /// #246: a request on a task the user started is never refused by Chef: a deny
    /// hands it to the user, who decides it; Chef may still allow one. The digest tells
    /// Chef who started the task, and `start_task` refuses an agent that is not
    /// configured, naming the ones that are.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_never_refuses_the_users_own_task() {
        use openchef_core::{ApprovalKind, ApprovalStatus, DecidedBy};
        use serde_json::json;
        let d = Desk::open().await;
        let (id, asked) = d.ask(ApprovalKind::Command, true).await;
        let deny = d
            .hands
            .act("deny", json!({"request": id, "reason": "unexplained"}))
            .await;
        assert!(
            !deny.refused && deny.text.contains("went to the user"),
            "{deny:?}"
        );
        let r = d.s.approval(id).await.unwrap();
        assert_eq!(r.status, ApprovalStatus::Pending, "the user decides it");
        assert!(!r.chef, "no longer Chef's");
        d.s.decide(id, ApprovalStatus::Allowed, None).await.unwrap();
        let got = asked.await.unwrap();
        assert_eq!(
            (got.status, got.decided_by),
            (ApprovalStatus::Allowed, Some(DecidedBy::User))
        );
        let detail = d.s.get(&d.task.id).await.unwrap();
        let view = super::task_view(&detail, &[], None, time::OffsetDateTime::now_utc());
        assert_eq!(view["started_by"], "user");
        assert_eq!(view["workspace"], "folder", "#313: Chef sees a folder task");
        let ghost = d
            .hands
            .act(
                "start_task",
                json!({"conversation": 1, "kind": "run", "prompt": "x", "agent": "claude", "reason": "r"}),
            )
            .await;
        assert!(
            ghost.refused
                && ghost
                    .text
                    .contains("\"claude\" is not configured; use one of: opus, gpt"),
            "{ghost:?}"
        );
        let task = d.task.id.to_string();
        let users = d
            .hands
            .act("cancel", json!({"task": task, "reason": "loops"}))
            .await;
        assert!(
            users.refused && users.text.contains("started by the user"),
            "{users:?}"
        );
        d.chef_started().await;
        let cancelled = d
            .hands
            .act("cancel", json!({"task": task, "reason": "loops"}))
            .await;
        assert!(!cancelled.refused, "{cancelled:?}");
        let t = d.s.get(&d.task.id).await.unwrap().task;
        assert_eq!(
            t.reason.as_deref(),
            Some("cancelled by Chef: loops"),
            "a Chef cancel is not the user's"
        );
        d.close().await;
    }

    /// D-046: Chef settles a permission request only with a reason, records it as
    /// Chef's decision, and leaves questions to the user.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_approves_with_a_reason_never_questions() {
        use openchef_core::{ApprovalKind, ApprovalStatus, DecidedBy};
        use serde_json::json;
        let d = Desk::open().await;
        let (id, asked) = d.ask(ApprovalKind::Command, true).await;
        let no_reason = d.hands.act("approve", json!({"request": id})).await;
        assert!(
            no_reason.refused && no_reason.text.contains("reason"),
            "{no_reason:?}"
        );
        let done = d
            .hands
            .act(
                "approve",
                json!({"request": id, "reason": "tests are routine"}),
            )
            .await;
        assert!(!done.refused, "{done:?}");
        let got = asked.await.unwrap();
        assert_eq!(
            (got.status, got.decided_by),
            (ApprovalStatus::Allowed, Some(DecidedBy::Chef))
        );
        assert_eq!(got.answer.as_deref(), Some("Chef: tests are routine"));
        let again = d
            .hands
            .act("deny", json!({"request": id, "reason": "late"}))
            .await;
        assert!(
            again.refused && again.text.contains("not pending"),
            "{again:?}"
        );

        let (qid, question) = d.ask(ApprovalKind::Question, false).await;
        let refused = d
            .hands
            .act("approve", json!({"request": qid, "reason": "guess"}))
            .await;
        assert!(
            refused.refused && refused.text.contains("question"),
            "{refused:?}"
        );
        d.s.decide(qid, ApprovalStatus::Answered, Some("postgres".into()))
            .await
            .unwrap();
        question.await.unwrap();
        assert_eq!(
            d.actions().await,
            [format!("approve: request {id}: tests are routine")]
        );
        d.close().await;
    }

    /// A request not routed to Chef is the user's; one Chef leaves past its window is
    /// handed to the user and Chef can no longer decide it.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_only_decides_its_own_requests_in_time() {
        use openchef_core::{ApprovalKind, ApprovalStatus};
        use serde_json::json;
        let d = Desk::open().await;
        let (users, theirs) = d.ask(ApprovalKind::Command, false).await;
        let refused = d
            .hands
            .act("approve", json!({"request": users, "reason": "looks fine"}))
            .await;
        assert!(
            refused.refused && refused.text.contains("user's"),
            "{refused:?}"
        );
        d.s.decide(users, ApprovalStatus::Denied, None)
            .await
            .unwrap();
        theirs.await.unwrap();

        let (late, waiting) = d.ask(ApprovalKind::Command, true).await;
        // Past Chef's 2 s window the request is handed to the user: wait for that, not
        // for a fixed time a loaded runner may overrun (#187).
        let open = openchef_store::ApprovalFilter {
            pending: true,
            ..openchef_store::ApprovalFilter::default()
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            let now = d.s.approvals(open.clone()).await.unwrap();
            if now.iter().any(|a| a.id == late && !a.chef) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "handed to the user: {now:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let too_late = d
            .hands
            .act("approve", json!({"request": late, "reason": "fine"}))
            .await;
        assert!(too_late.refused, "{too_late:?}");
        d.s.decide(late, ApprovalStatus::Allowed, None)
            .await
            .unwrap();
        assert_eq!(waiting.await.unwrap().status, ApprovalStatus::Allowed);
        d.close().await;
    }

    /// D-068: the user may decide a request Chef is still deciding; their decision
    /// wins, and Chef's later one is recorded as superseded, not refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_users_decision_supersedes_chefs() {
        use openchef_core::{ApprovalKind, ApprovalStatus};
        use serde_json::json;
        let d = Desk::open().await;
        let (id, asked) = d.ask(ApprovalKind::Command, true).await;
        d.s.decide(id, ApprovalStatus::Denied, None).await.unwrap();
        assert_eq!(asked.await.unwrap().status, ApprovalStatus::Denied);
        let late = d
            .hands
            .act("approve", json!({"request": id, "reason": "routine"}))
            .await;
        assert!(
            !late.refused && late.text.contains("denied by the user"),
            "{late:?}"
        );
        assert_eq!(
            d.actions().await,
            [format!(
                "approve: request {id}: routine; superseded by the user"
            )]
        );
        d.close().await;
    }

    /// D-068: Chef hears at its next turn that the user overruled its "allow"; that
    /// alone starts no turn.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_overrule_reaches_chefs_next_digest() {
        let r = rig(settings(60, 60));
        r.fake.push([Turn::completed("noted")]);
        let mut ev = Event::new(
            &r.task,
            time::OffsetDateTime::now_utc(),
            EventKind::ApprovalDecided,
        );
        ev.approval = Some(
            serde_json::from_value(serde_json::json!({
                "id": 9, "task": r.task.to_string(), "agent": "opus", "kind": "command",
                "status": "denied", "summary": "rm -rf build", "decided_by": "user",
                "answer": openchef_engine::service::OVERRULED, "chef": true,
                "created_at": "2026-12-06T00:00:00Z", "expires_at": "2026-12-06T01:00:00Z"
            }))
            .unwrap(),
        );
        ChefTap(r.chef.clone()).publish(ev);
        r.publish(EventKind::StepStarted, None);
        r.until("one turn", |s| s.turns == 1 && s.state == "idle")
            .await;
        let whys = r.whys.lock().unwrap().clone();
        assert_eq!(
            whys[0],
            [
                format!("task {} step 1 started", r.task),
                format!(
                    "the user overruled your allow of request 9: task {} rm -rf build",
                    r.task
                ),
            ],
            "one digest, the overrule with the step: {whys:?}"
        );
        r.chef.stop().await;
    }

    /// No tool beyond Chef's list; plans are validated; `cancel` stops the task and is
    /// recorded with its reason.
    /// D-061: approving needs the user's yes said after Chef presented the task in the
    /// same conversation; `auto_start` and `merge = ask` change who must agree.
    #[tokio::test(flavor = "multi_thread")]
    async fn consent_is_a_newer_user_message_in_the_same_conversation() {
        use serde_json::json;
        let d = Desk::open().await;
        let task = d.task.id.to_string();
        let folder = d.s.get(&d.task.id).await.unwrap().task.repo_root.clone();
        let approve = |consent: Option<i64>| json!({"task": task, "consent": consent, "reason": "the user agreed"});
        let (conv, early) = d.s.user_said(&folder, None, "go ahead").await.unwrap();
        let none = d.hands.act("approve_plan", approve(Some(early.id))).await;
        assert!(none.refused && none.text.contains("present"), "{none:?}");

        let shown =
            d.s.chef_said(conv.id, "the plan", vec![task.clone()])
                .await
                .unwrap();
        let older = d.hands.act("approve_plan", approve(Some(early.id))).await;
        assert!(
            older.refused && older.text.contains("does not answer"),
            "{older:?}"
        );
        let missing = d.hands.act("approve_plan", approve(None)).await;
        assert!(
            missing.refused && missing.text.contains("consent"),
            "{missing:?}"
        );
        let chefs = d.hands.act("approve_plan", approve(Some(shown.id))).await;
        assert!(
            chefs.refused && chefs.text.contains("not the user's"),
            "{chefs:?}"
        );
        let (_, elsewhere) = d.s.user_said(&folder, None, "yes").await.unwrap();
        let other = d
            .hands
            .act("approve_plan", approve(Some(elsewhere.id)))
            .await;
        assert!(
            other.refused && other.text.contains("does not answer"),
            "{other:?}"
        );

        // A valid yes passes the check; the service then refuses: the task is no plan.
        let (_, yes) =
            d.s.user_said(&folder, Some(conv.id), "yes, go")
                .await
                .unwrap();
        let passed = d.hands.act("approve_plan", approve(Some(yes.id))).await;
        assert!(
            passed.refused && !passed.text.contains("consent"),
            "{passed:?}"
        );
        // D-071: `config/reload` hands the actor new values; the next call follows them.
        d.rig
            .chef
            .configure(Settings {
                auto_start: true,
                ..settings(60, 60)
            })
            .await;
        let auto = d.hands.act("approve_plan", approve(None)).await;
        assert!(auto.refused && !auto.text.contains("consent"), "{auto:?}");

        let merge =
            |consent: Option<i64>| json!({"task": task, "consent": consent, "reason": "done"});
        let running = d.hands.act("merge_task", merge(None)).await;
        assert!(
            running.refused && running.text.contains("done"),
            "{running:?}"
        );
        d.rig
            .chef
            .configure(Settings {
                merge: openchef_config::MergePolicy::Ask,
                ..settings(60, 60)
            })
            .await;
        let ask = d.hands.act("merge_task", merge(None)).await;
        assert!(ask.refused && ask.text.contains("consent"), "{ask:?}");
        d.close().await;
    }

    /// D-061: a yes answers one presentation of one task and is spent by the action it
    /// allowed. The plan's yes does not also merge, and a yes to another task's
    /// presentation does not count for this one.
    #[tokio::test(flavor = "multi_thread")]
    async fn consent_is_spent_once_on_one_task() {
        use serde_json::json;
        let d = Desk::open().await;
        d.rig
            .chef
            .configure(Settings {
                merge: openchef_config::MergePolicy::Ask,
                ..settings(60, 60)
            })
            .await;
        let id = d.task.id.clone();
        let task = id.to_string();
        let folder = d.s.get(&id).await.unwrap().task.repo_root.clone();
        let merge = |consent: i64| json!({"task": task, "consent": consent, "reason": "done"});
        let (conv, _) = d.s.user_said(&folder, None, "hi").await.unwrap();
        d.s.chef_said(conv.id, "the plan", vec![task.clone()])
            .await
            .unwrap();
        let (_, plan_yes) =
            d.s.user_said(&folder, Some(conv.id), "yes, go")
                .await
                .unwrap();
        // What approve_plan records when it spends that yes.
        let yes = super::consent(&d.s, &id, Some(plan_yes.id)).await.unwrap();
        d.s.chef_action(&id, "chef", "approve_plan", &format!("agreed; {yes}"))
            .await
            .unwrap();

        let reused = d.hands.act("merge_task", merge(plan_yes.id)).await;
        assert!(
            reused.refused && reused.text.contains("already used"),
            "{reused:?}"
        );
        // A later user message is no yes to a merge Chef never presented.
        let (_, chatter) =
            d.s.user_said(&folder, Some(conv.id), "how is it going?")
                .await
                .unwrap();
        let unasked = d.hands.act("merge_task", merge(chatter.id)).await;
        assert!(
            unasked.refused && unasked.text.contains("already used"),
            "{unasked:?}"
        );

        // A yes that answers another task's presentation is not this task's.
        d.s.chef_said(conv.id, "the result, merge?", vec![task.clone()])
            .await
            .unwrap();
        d.s.chef_said(conv.id, "another plan", vec!["t-other".into()])
            .await
            .unwrap();
        let (_, other_yes) = d.s.user_said(&folder, Some(conv.id), "yes").await.unwrap();
        let crossed = d.hands.act("merge_task", merge(other_yes.id)).await;
        assert!(
            crossed.refused && crossed.text.contains("another presentation"),
            "{crossed:?}"
        );

        // Presented anew and agreed anew: the consent passes; the service then refuses
        // because the task is not done.
        d.s.chef_said(conv.id, "the result, merge?", vec![task.clone()])
            .await
            .unwrap();
        let (_, merge_yes) =
            d.s.user_said(&folder, Some(conv.id), "merge it")
                .await
                .unwrap();
        let passed = d.hands.act("merge_task", merge(merge_yes.id)).await;
        assert!(
            passed.refused && !passed.text.contains("consent") && !passed.text.contains("used"),
            "{passed:?}"
        );
        d.close().await;
    }

    /// R7.O2: `task_status` reads a task back as JSON, steps included.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_reads_a_task_back() {
        use serde_json::json;
        let d = Desk::open().await;
        let task = d.task.id.to_string();
        let status = d.hands.act("task_status", json!({"task": task})).await;
        assert!(!status.refused, "{status:?}");
        let v: serde_json::Value = serde_json::from_str(&status.text).unwrap();
        assert_eq!(v["task"], task.as_str());
        assert!(v["steps"].as_array().is_some_and(|s| !s.is_empty()), "{v}");
        assert!(
            d.hands
                .act("task_status", json!({"task": "nope"}))
                .await
                .refused
        );
        d.close().await;
    }

    /// `chat/send` with `params` on the desk's conversations, as a client calls it: the
    /// conversation and what Chef was handed.
    async fn send_choosing(d: &Desk, params: serde_json::Value) -> (i64, crate::chat::Said) {
        let (tx, rx) = std::sync::mpsc::channel();
        let on_said: crate::chat::OnSaid = Arc::new(move |said| {
            tx.send(said).unwrap();
            Box::pin(async {})
        });
        let sent = crate::chat::tests::send(d.hands.chat.as_ref().unwrap(), on_said, params)
            .await
            .unwrap();
        let sent: openchef_api::ChatSent = serde_json::from_value(sent).unwrap();
        (sent.conversation.id, rx.try_recv().unwrap())
    }

    /// The task a `start_task` answer names.
    fn started_id(text: &str) -> TaskId {
        text.split_whitespace().nth(2).unwrap().parse().unwrap()
    }

    /// #147 (D-070): the choices sent with a message reach Chef's prompt, and the work
    /// Chef starts in that conversation takes them over Chef's own: the pin, importance
    /// and permission mode for a run, the workspace mode for a pipeline.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_starts_work_with_the_users_choices() {
        use openchef_core::{Importance, Mode, PermissionMode};
        use serde_json::json;
        let d = Desk::open().await;
        let other = d.dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let (conv, said) = send_choosing(
            &d,
            json!({"dir": other.display().to_string(), "text": "tidy up", "agent": "opus",
                   "mode": "team", "importance": "high", "permissionMode": "plan"}),
        )
        .await;
        let chosen = "agent opus, mode team, importance high, permissions plan";
        assert_eq!(said.choices.summary(), chosen);
        let prompt = super::user_messages(&[said]);
        assert!(
            prompt.contains(&format!(
                "[the user's choices for work started here: {chosen}]\ntidy up"
            )),
            "{prompt}"
        );
        let started = d
            .hands
            .act(
                "start_task",
                json!({"conversation": conv, "prompt": "tidy up", "kind": "run", "agent": "gpt",
                       "importance": "low", "reason": "small"}),
            )
            .await;
        assert!(
            !started.refused && started.text.ends_with(chosen),
            "{started:?}"
        );
        let t = d.s.get(&started_id(&started.text)).await.unwrap().task;
        assert_eq!(
            (t.agent_pin.as_deref(), t.importance, t.permissions, t.mode),
            (
                Some("opus"),
                Importance::High,
                PermissionMode::Plan,
                Mode::Isolated
            ),
            "the user's choices win; a run is never team"
        );

        let repo = d.dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        ] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(ok.success(), "git {args:?}");
        }
        let (conv, _) = send_choosing(
            &d,
            json!({"dir": repo.display().to_string(), "text": "build it", "mode": "team"}),
        )
        .await;
        let planned = d
            .hands
            .act(
                "start_task",
                json!({"conversation": conv, "prompt": "build it", "kind": "pipeline",
                       "reason": "needs a plan"}),
            )
            .await;
        assert!(!planned.refused, "{planned:?}");
        let t = d.s.get(&started_id(&planned.text)).await.unwrap().task;
        assert_eq!(t.mode, Mode::Team, "a pipeline takes the workspace mode");
        d.close().await;
    }

    /// #147: a message without choices leaves the work to Chef as before and forgets
    /// what an earlier message chose; a choice outside its vocabulary is refused before
    /// anything is recorded.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_keeps_its_own_choices_when_the_user_sends_none() {
        use openchef_core::{Importance, Mode};
        use serde_json::json;
        let d = Desk::open().await;
        let other = d.dir.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let dir = other.display().to_string();
        let bad = crate::chat::tests::send(
            d.hands.chat.as_ref().unwrap(),
            Arc::new(|_| Box::pin(async {})),
            json!({"dir": dir, "text": "tidy up", "mode": "solo"}),
        )
        .await;
        assert!(bad.is_err(), "{bad:?}");
        assert!(
            d.s.conversations(&other, 10).await.unwrap().is_empty(),
            "nothing recorded"
        );

        let (conv, _) = send_choosing(
            &d,
            json!({"dir": dir, "text": "tidy up", "agent": "gpt", "importance": "critical"}),
        )
        .await;
        let (again, said) = send_choosing(
            &d,
            json!({"dir": dir, "conversation": conv, "text": "as you see fit"}),
        )
        .await;
        assert_eq!(again, conv);
        assert_eq!(said.choices, crate::chat::Choices::default());
        assert!(!super::user_messages(&[said]).contains("choices"));
        let started = d
            .hands
            .act(
                "start_task",
                json!({"conversation": conv, "prompt": "tidy up", "kind": "run", "agent": "opus",
                       "importance": "high", "reason": "small"}),
            )
            .await;
        assert!(
            !started.refused && !started.text.contains("choices"),
            "{started:?}"
        );
        let t = d.s.get(&started_id(&started.text)).await.unwrap().task;
        assert_eq!(
            (t.agent_pin.as_deref(), t.importance, t.mode, t.permissions),
            (
                Some("opus"),
                Importance::High,
                Mode::Isolated,
                d.task.permissions
            ),
            "Chef's own choices, the folder's permission mode"
        );
        d.close().await;
    }

    /// D-067: with `[sandbox] default` on, Chef's tasks are sandboxed too; this daemon
    /// cannot sandbox, so the task is refused rather than run on the host.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_starts_tasks_in_the_users_mode() {
        use serde_json::json;
        let mut d = Desk::open().await;
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(
            &config,
            "[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\n\
             [agents.opus]\nruntime = \"claude\"\npool = \"p\"\ntier = \"frontier\"\n\
             [sandbox]\ndefault = true\n",
        )
        .unwrap();
        d.hands.config_file = Some(config);
        let other = home.path().join("other");
        std::fs::create_dir_all(&other).unwrap();
        let (conv, _) = d.s.user_said(&other, None, "add a page").await.unwrap();
        let r = d
            .hands
            .act(
                "start_task",
                json!({"conversation": conv.id, "prompt": "add a page", "kind": "run", "reason": "small"}),
            )
            .await;
        assert!(r.refused && r.text.contains("cannot sandbox"), "{r:?}");
        d.close().await;
    }

    /// R7.O2: `say` speaks in a conversation and links the task it is about;
    /// `start_task` starts work in the conversation's project; `task_status` reads a
    /// task back; bad calls are refused with the reason.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_speaks_and_starts_work_in_a_conversation() {
        use serde_json::json;
        let d = Desk::open().await;
        let folder = d.s.get(&d.task.id).await.unwrap().task.repo_root.clone();
        let (conv, _) =
            d.s.user_said(&folder, None, "add a dark mode")
                .await
                .unwrap();
        let task = d.task.id.to_string();

        let said = d
            .hands
            .act(
                "say",
                json!({"conversation": conv.id, "text": "Here is the plan.", "about": task}),
            )
            .await;
        assert!(!said.refused, "{said:?}");
        let (_, messages) = d.s.conversation(conv.id, 10).await.unwrap();
        let last = messages.last().unwrap();
        assert_eq!(
            (last.role.as_str(), last.text.as_str()),
            ("chef", "Here is the plan.")
        );
        assert_eq!(last.tasks, std::slice::from_ref(&task));
        assert!(
            d.actions()
                .await
                .iter()
                .any(|a| a.starts_with("say: said in conversation"))
        );

        for (args, why) in [
            (
                json!({"conversation": 999, "text": "hi"}),
                "unknown conversation",
            ),
            (json!({"conversation": conv.id, "text": "  "}), "empty text"),
            (
                json!({"conversation": conv.id, "text": "hi", "about": "nope"}),
                "bad task",
            ),
        ] {
            assert!(d.hands.act("say", args).await.refused, "{why}");
        }

        // The service's refusal reaches Chef: the folder is busy with the desk's task.
        let busy = d
            .hands
            .act(
                "start_task",
                json!({"conversation": conv.id, "prompt": "add a dark mode", "kind": "run", "reason": "small change"}),
            )
            .await;
        assert!(busy.refused && busy.text.contains("is working"), "{busy:?}");
        let other =
            d.s.get(&d.task.id)
                .await
                .unwrap()
                .task
                .repo_root
                .with_file_name("other");
        std::fs::create_dir_all(&other).unwrap();
        let (elsewhere, _) = d.s.user_said(&other, None, "tidy up").await.unwrap();
        let started = d
            .hands
            .act(
                "start_task",
                json!({"conversation": elsewhere.id, "prompt": "tidy up", "kind": "run", "reason": "small change"}),
            )
            .await;
        assert!(
            !started.refused && started.text.starts_with("started run "),
            "{started:?}"
        );
        let id: openchef_core::TaskId = started
            .text
            .split_whitespace()
            .nth(2)
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(d.s.get(&id).await.unwrap().task.repo_root, elsewhere.folder);
        let wrong = d
            .hands
            .act(
                "start_task",
                json!({"conversation": conv.id, "prompt": "x", "kind": "later", "reason": "r"}),
            )
            .await;
        assert!(wrong.refused && wrong.text.contains("kind"), "{wrong:?}");
        let ghost = d
            .hands
            .act(
                "start_task",
                json!({"conversation": elsewhere.id, "prompt": "x", "kind": "run", "agent": "ghost", "reason": "r"}),
            )
            .await;
        assert!(
            ghost.refused,
            "the service refuses an unknown agent: {ghost:?}"
        );

        d.close().await;
    }

    /// A scripted Chef turn that holds until the test lets it end: `started` fires once
    /// the turn is under way.
    fn gated(
        fail: bool,
    ) -> (
        Turn,
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (started, on) = tokio::sync::oneshot::channel();
        let (go, wait) = std::sync::mpsc::channel();
        let turn = Turn {
            edit: Some(Box::new(move |_| {
                let _started = started.send(());
                wait.recv_timeout(Duration::from_secs(20))
                    .map_err(|e| e.to_string())
            })),
            fail: fail.then(|| {
                openchef_runtime::Failure::new(openchef_runtime::FailureKind::Crashed, "boom")
            }),
            text: "answered".into(),
            ..Turn::default()
        };
        (turn, on, go)
    }

    /// #206: a failed turn's message comes again, but what that turn already did is not
    /// done twice: the retry hears what ran, and the same call answers with what it did.
    // The gate blocks one worker while Chef's tools run on the others.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_failed_turn_does_not_run_its_tools_again() {
        use serde_json::json;
        let d = Desk::open().await;
        let other = d.task.repo_root.with_file_name("other");
        std::fs::create_dir_all(&other).unwrap();
        let (conv, _) = d.s.user_said(&other, None, "tidy up").await.unwrap();
        let (first, first_on, first_go) = gated(true);
        let (retry, retry_on, retry_go) = gated(false);
        d.rig.fake.push([first, retry]);
        d.rig
            .chef
            .said(crate::chat::Said {
                conversation: conv.id,
                folder: other.display().to_string(),
                text: "tidy up".into(),
                choices: crate::chat::Choices::default(),
            })
            .await;
        let start = |reason: &str| json!({"conversation": conv.id, "prompt": "tidy up", "kind": "run", "reason": reason});
        first_on.await.unwrap();
        let started = d.hands.act("start_task", start("small")).await;
        assert!(!started.refused, "{started:?}");
        first_go.send(()).unwrap();

        retry_on.await.unwrap();
        let sent = d.rig.fake.turns();
        assert!(
            sent[1].contains("already ran") && sent[1].contains(&started.text),
            "the retry hears what ran: {}",
            sent[1]
        );
        let again = d.hands.act("start_task", start("small change")).await;
        assert!(
            !again.refused && again.text.contains(&started.text),
            "{again:?}"
        );
        let tasks =
            d.s.list(openchef_store::TaskFilter::default())
                .await
                .unwrap();
        assert_eq!(tasks.len(), 2, "the desk's task and one started: {tasks:?}");
        retry_go.send(()).unwrap();
        d.rig
            .until("answered", |s| s.note.as_deref() == Some("answered"))
            .await;
        d.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn chef_task_tools_are_checked() {
        use serde_json::json;
        let d = Desk::open().await;
        let task = d.task.id.to_string();
        let bad_plan = d
            .hands
            .act(
                "edit_plan",
                json!({"task": task, "plan": "{}", "reason": "x"}),
            )
            .await;
        assert!(bad_plan.refused, "{bad_plan:?}");
        let unknown = d
            .hands
            .act("set_mode", json!({"task": task, "reason": "faster"}))
            .await;
        assert!(
            unknown.refused && unknown.text.contains("unknown tool"),
            "{unknown:?}"
        );
        let attempt = d.running_attempt().await;
        let ghost = d
            .hands
            .act(
                "reassign",
                json!({"task": task, "attempt": attempt, "agent": "ghost", "reason": "stuck"}),
            )
            .await;
        assert!(ghost.refused && ghost.text.contains("ghost"), "{ghost:?}");
        // #107: a message needs a reason, as Chef's other tools do.
        let bare = d
            .hands
            .act(
                "message",
                json!({"task": task, "attempt": attempt, "text": "run the tests first"}),
            )
            .await;
        assert!(bare.refused && bare.text.contains("reason"), "{bare:?}");
        let told = d
            .hands
            .act(
                "message",
                json!({"task": task, "attempt": attempt, "text": "run the tests first", "reason": "it skipped them"}),
            )
            .await;
        assert!(!told.refused, "{told:?}");
        d.chef_started().await; // #246: Chef cancels only a task it started
        let cancelled = d
            .hands
            .act("cancel", json!({"task": task, "reason": "loops forever"}))
            .await;
        assert!(!cancelled.refused, "{cancelled:?}");
        let t = d.s.get(&d.task.id).await.unwrap().task;
        assert_eq!(t.status, openchef_core::TaskStatus::Cancelled);
        let ghost_heir = d
            .hands
            .act(
                "nominate_successor",
                json!({"agent": "ghost", "reason": "most headroom"}),
            )
            .await;
        assert!(ghost_heir.refused, "{ghost_heir:?}");
        let actions = d.actions().await;
        assert_eq!(
            actions[4..],
            [
                format!(
                    "message: attempt {attempt}: run the tests first (reason: it skipped them)"
                ),
                "start_task: for conversation 1: test".to_owned(),
                "cancel: loops forever".to_owned()
            ]
        );
        assert!(
            actions[0].starts_with("edit_plan: refused: ")
                && actions[1] == "set_mode: refused: unknown tool set_mode"
                && actions[2].starts_with("reassign: refused: ")
                && actions[3].starts_with("message: refused: "),
            "refused calls are recorded too: {actions:?}"
        );
        let kept: Vec<String> =
            d.s.get(&d.task.id)
                .await
                .unwrap()
                .chef
                .iter()
                .map(|c| format!("{} {}", c.agent, c.tool))
                .collect();
        assert_eq!(
            kept,
            [
                "chef edit_plan",
                "chef set_mode",
                "chef reassign",
                "chef message",
                "chef message",
                "opus start_task",
                "chef cancel"
            ],
            "stored for status"
        );
        d.close().await;
    }

    /// D-069: `reassign` takes exactly one of `agent` or `runtime`; by runtime the router
    /// picks, and a runtime with no agent that fits is refused with the router's reason.
    #[tokio::test(flavor = "multi_thread")]
    async fn reassign_takes_an_agent_or_a_runtime() {
        use serde_json::json;
        let d = Desk::open().await;
        let task = d.task.id.to_string();
        let attempt = d.running_attempt().await;
        let refusals = [
            (json!({}), "exactly one of agent or runtime"),
            (
                json!({"agent": "opus", "runtime": "claude"}),
                "exactly one of agent or runtime",
            ),
            (json!({"runtime": "gemini"}), "gemini"),
            (json!({"runtime": "codex"}), "no codex agent"),
        ];
        for (form, why) in refusals {
            let mut args = json!({"task": task, "attempt": attempt, "reason": "stuck"});
            args.as_object_mut()
                .unwrap()
                .extend(form.as_object().unwrap().clone());
            let out = d.hands.act("reassign", args).await;
            assert!(out.refused && out.text.contains(why), "{form}: {out:?}");
        }
        let moved = d
            .hands
            .act(
                "reassign",
                json!({"task": task, "attempt": attempt, "runtime": "claude", "reason": "stuck"}),
            )
            .await;
        assert!(!moved.refused, "{moved:?}");
        assert_eq!(
            d.actions().await.last().unwrap(),
            &format!("reassign: attempt {attempt}: to opus: stuck"),
            "the router's pick is recorded"
        );
        d.close().await;
    }

    /// #107 (R7.C2): `add_step` and `remove_step` change a plan awaiting approval with
    /// `edit_plan`'s validation, and are recorded with their reasons.
    #[tokio::test(flavor = "multi_thread")]
    async fn chef_adds_and_removes_steps_before_approval() {
        use serde_json::json;
        let d = Desk::open().await;
        let _running = d.running_attempt().await;
        let step = |title: &str| {
            json!({"title": title, "prompt": format!("Do: {title}"), "files": ["out.txt"],
                "verify": null, "size": "small", "importance": "normal", "reason": "needed"})
        };
        let id = d.planned(vec![step("a"), step("b")]).await;
        let task = id.to_string();
        let titles = || async { d.step_titles(&id).await };
        assert_eq!(titles().await, ["a", "b"]);

        let first = d
            .hands
            .act(
                "add_step",
                json!({"task": task, "step": step("tests"), "after": 0, "reason": "nothing tests it"}),
            )
            .await;
        assert!(!first.refused, "{first:?}");
        let last = d
            .hands
            .act(
                "add_step",
                json!({"task": task, "step": step("docs"), "reason": "the README is stale"}),
            )
            .await;
        assert!(!last.refused, "{last:?}");
        assert_eq!(titles().await, ["tests", "a", "b", "docs"]);
        let gone = d
            .hands
            .act(
                "remove_step",
                json!({"task": task, "step": 3, "reason": "a already does it"}),
            )
            .await;
        assert!(!gone.refused, "{gone:?}");
        assert_eq!(titles().await, ["tests", "a", "docs"]);

        for (tool, args, why) in [
            (
                "add_step",
                json!({"task": task, "step": {"title": "x"}, "reason": "r"}),
                "not valid",
            ),
            (
                "add_step",
                json!({"task": task, "step": step("x"), "after": 9, "reason": "r"}),
                "no step 9",
            ),
            (
                "add_step",
                json!({"task": task, "step": {"title": "x", "prompt": "p", "files": ["../out"], "verify": null, "size": "small", "importance": "normal", "reason": "r"}, "reason": "r"}),
                "not valid",
            ),
            (
                "add_step",
                json!({"task": task, "step": step("x")}),
                "reason",
            ),
            (
                "remove_step",
                json!({"task": task, "step": 0, "reason": "r"}),
                "no step 0",
            ),
            (
                "remove_step",
                json!({"task": d.task.id.to_string(), "step": 1, "reason": "r"}),
                "approval",
            ),
        ] {
            let r = d.hands.act(tool, args).await;
            assert!(r.refused && r.text.contains(why), "{tool} {why}: {r:?}");
        }
        assert_eq!(
            titles().await,
            ["tests", "a", "docs"],
            "refusals change nothing"
        );

        let moves: Vec<String> =
            d.s.get(&id)
                .await
                .unwrap()
                .chef
                .iter()
                .filter(|c| !c.message.starts_with("refused"))
                .map(|c| format!("{}: {}", c.tool, c.message))
                .collect();
        assert_eq!(
            moves,
            [
                "add_step: step 1 \"tests\": nothing tests it",
                "add_step: step 4 \"docs\": the README is stale",
                "remove_step: step 3 \"b\": a already does it",
            ]
        );
        d.close().await;
    }

    struct NoQuota;

    impl crate::router::QuotaSource for NoQuota {
        fn view(&self) -> Arc<crate::quota::View> {
            Arc::default()
        }

        fn now(&self) -> time::OffsetDateTime {
            time::OffsetDateTime::now_utc()
        }
    }

    /// #148, D-071: `config/reload` applies saved `/settings` values to the router and
    /// Chef without a restart; an invalid file changes nothing; the answer names the
    /// keys that need a restart.
    #[tokio::test]
    async fn config_reload_applies_without_a_restart() {
        const CFG: &str = "[pools.p]
provider = \"anthropic\"
billing = \"subscription\"
            max_concurrent = 1
[agents.opus]
runtime = \"claude\"
model = \"opus\"
            pool = \"p\"
tier = \"frontier\"
";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, CFG).unwrap();
        let cfg = openchef_config::Config::load(&path).unwrap();
        let router = crate::router::QuotaRouter::new(&cfg, Arc::new(NoQuota));
        let r = rig(Settings::from(&cfg.chef));
        let reload = || crate::settings::reload(&router, &r.chef, path.clone());

        let saved = CFG.replace("max_concurrent = 1", "max_concurrent = 3")
            + "[chef]
spare_below = 0.5
auto_start = true
merge = \"ask\"
";
        std::fs::write(&path, &saved).unwrap();
        let done = reload().await.unwrap();
        assert_eq!(
            done.live,
            [
                "chef.auto_start",
                "chef.merge",
                "chef.spare_below",
                "pools.p.max_concurrent"
            ]
        );
        assert!(done.restart.is_empty(), "{done:?}");
        assert_eq!(router.capacity("p"), 3);
        assert!((router.config().chef.spare_below - 0.5).abs() < 1e-9);
        let chef = r.chef.settings().await.unwrap();
        assert!(chef.auto_start);
        assert_eq!(chef.merge, openchef_config::MergePolicy::Ask);

        std::fs::write(
            &path,
            saved.replace("spare_below = 0.5", "spare_below = 0.1"),
        )
        .unwrap();
        let err = reload().await.unwrap_err();
        assert!(err.message.contains("chef.spare_below"), "{}", err.message);
        assert_eq!(router.capacity("p"), 3, "an invalid file changes nothing");
        assert!((router.config().chef.spare_below - 0.5).abs() < 1e-9);
        assert!(r.chef.settings().await.unwrap().auto_start);

        std::fs::write(
            &path,
            saved.replace(
                "pool = \"p\"",
                "pool = \"p\"
effort = \"high\"",
            ),
        )
        .unwrap();
        let later = reload().await.unwrap();
        assert!(later.live.is_empty(), "{later:?}");
        assert_eq!(later.restart, ["agents.opus.effort"]);
        r.chef.stop().await;
    }
}
