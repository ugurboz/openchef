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

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openchef_engine::{Agent, DynSession, Event, EventKind, Runtimes, Sink};
use openchef_runtime::{BoxFuture, EventBody, SessionSpec, TurnInput};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// Commands queued for the actor; events beyond this are dropped (they only trigger).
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

/// Chef's role, sent once at the start of every session.
pub(crate) const SYSTEM: &str = "You are Chef, the supervisor of OpenChef, a local \
orchestrator of AI coding agents. You read digests of the running tasks: status, step, \
phase, elapsed time, attempts, the last tool calls, open findings, quota and pending \
requests. Your job is to notice stalls, loops and waste early. You cannot change \
permissions, rules or budgets. Answer each digest in at most three short lines: what \
you see and what you would do. Be brief.";

/// What Chef needs from the daemon. The daemon implements it over the service, the
/// router and quota; tests implement it with fixed answers.
pub(crate) trait Kitchen: Send + Sync + 'static {
    /// Chef's agent now.
    fn agent(&self) -> Result<Agent, String>;
    /// The session settings for Chef on `agent`.
    fn spec(&self, agent: &Agent) -> Result<SessionSpec, String>;
    /// A digest of the daemon's work for these triggers.
    fn digest(&self, why: Vec<String>, tools: Recent) -> BoxFuture<'static, String>;
}

/// The last tool calls per task, oldest first.
pub(crate) type Recent = BTreeMap<String, Vec<String>>;

/// `[chef]` as the actor uses it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    /// Chef runs.
    pub(crate) enabled: bool,
    /// At most one heartbeat digest this often while work runs.
    pub(crate) heartbeat: Duration,
    /// Silence after which an attempt counts as stalled.
    pub(crate) stall_after: Duration,
}

impl From<&openchef_config::Chef> for Settings {
    fn from(c: &openchef_config::Chef) -> Self {
        Self {
            enabled: c.enabled,
            heartbeat: Duration::from_secs(c.heartbeat.into()),
            stall_after: Duration::from_secs(c.stall_after.into()),
        }
    }
}

/// What `chef status` shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Status {
    /// Chef runs.
    pub(crate) enabled: bool,
    /// `off`, `idle`, `thinking`, or why Chef cannot work.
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
}

enum Command {
    Event(Box<Event>),
    Status(oneshot::Sender<Status>),
    Enable(bool, oneshot::Sender<Status>),
    Stop(oneshot::Sender<()>),
}

/// Opens a session.
type Opening = BoxFuture<'static, Result<Box<dyn DynSession>, String>>;

/// A session ready for a turn, or one still to open.
enum Session {
    Open(Box<dyn DynSession>),
    New(Opening),
}

impl Session {
    async fn ready(self) -> Result<Box<dyn DynSession>, String> {
        match self {
            Self::Open(s) => Ok(s),
            Self::New(open) => open.await,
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
        let actor = Actor {
            kitchen,
            runtimes,
            settings,
            activity: activity.clone(),
            session: None,
            agent: None,
            busy: false,
            pending: BTreeSet::new(),
            summary: None,
            tools: BTreeMap::new(),
            attempts: BTreeMap::new(),
            stalled: BTreeSet::new(),
            last_turn: None,
            status: Status {
                enabled: settings.enabled,
                state: state_of(settings.enabled),
                ..Status::default()
            },
        };
        drop(tokio::spawn(actor.run(rx)));
        Self { tx, activity }
    }

    /// Chef's state.
    pub(crate) async fn status(&self) -> Status {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Command::Status(reply)).await.is_err() {
            return stopped();
        }
        rx.await.unwrap_or_else(|_| stopped())
    }

    /// Turns Chef on or off for the daemon's life (`/chef on|off`).
    pub(crate) async fn enable(&self, on: bool) -> Status {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Command::Enable(on, reply)).await.is_err() {
            return stopped();
        }
        rx.await.unwrap_or_else(|_| stopped())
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

fn state_of(enabled: bool) -> String {
    if enabled { "idle" } else { "off" }.into()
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

/// Whether Chef needs to see `ev` itself (the rest only updates activity).
fn triggers(ev: &Event) -> bool {
    match ev.kind {
        EventKind::AttemptStarted
        | EventKind::AttemptEnded
        | EventKind::StepStarted
        | EventKind::StepFinished
        | EventKind::Stagnated => true,
        EventKind::Agent => matches!(
            ev.runtime.as_ref().map(|r| &r.body),
            Some(EventBody::ToolCall(_))
        ),
        EventKind::TaskStatus
        | EventKind::VerifyStarted
        | EventKind::VerifyFinished
        | EventKind::Notice
        | EventKind::ApprovalRequested
        | EventKind::ApprovalDecided
        | EventKind::ReviewStarted
        | EventKind::ReviewFinished
        | EventKind::CouncilStarted
        | EventKind::CouncilFinished
        | EventKind::ArbitrationStarted
        | EventKind::ArbitrationFinished
        | EventKind::StepIntegrated
        | EventKind::AuditStarted
        | EventKind::AuditFinished => false,
    }
}

struct Actor {
    kitchen: Arc<dyn Kitchen>,
    runtimes: Runtimes,
    settings: Settings,
    activity: Activity,
    session: Option<Box<dyn DynSession>>,
    agent: Option<Agent>,
    busy: bool,
    pending: BTreeSet<String>,
    /// The state summary a rotated session starts from.
    summary: Option<String>,
    tools: BTreeMap<String, VecDeque<String>>,
    /// Running attempts and where they belong (`task step N`).
    attempts: BTreeMap<i64, String>,
    /// Attempts already reported as stalled; cleared when they speak again.
    stalled: BTreeSet<i64>,
    last_turn: Option<Instant>,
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
                    Some(Command::Status(reply)) => drop(reply.send(self.status.clone())),
                    Some(Command::Enable(on, reply)) => {
                        self.settings.enabled = on;
                        self.status.enabled = on;
                        if !self.busy {
                            self.status.state = state_of(on);
                        }
                        if !on {
                            self.pending.clear();
                        }
                        drop(reply.send(self.status.clone()));
                    }
                    Some(Command::Stop(reply)) => {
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
            if !self.busy && self.settings.enabled && !self.pending.is_empty() {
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
                    self.attempts.insert(a, place);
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
            EventKind::TaskStatus
            | EventKind::VerifyStarted
            | EventKind::VerifyFinished
            | EventKind::Notice
            | EventKind::ApprovalRequested
            | EventKind::ApprovalDecided
            | EventKind::ReviewStarted
            | EventKind::ReviewFinished
            | EventKind::CouncilStarted
            | EventKind::CouncilFinished
            | EventKind::ArbitrationStarted
            | EventKind::ArbitrationFinished
            | EventKind::StepIntegrated
            | EventKind::AuditStarted
            | EventKind::AuditFinished => {}
        }
    }

    fn want(&mut self, why: String) {
        if self.settings.enabled {
            self.pending.insert(why);
        }
    }

    /// Stalls and the heartbeat; nothing while no attempt runs.
    fn tick(&mut self) {
        if !self.settings.enabled || self.attempts.is_empty() {
            return;
        }
        let now = Instant::now();
        let heard = self.activity.snapshot();
        let mut stalls = Vec::new();
        for (a, place) in &self.attempts {
            let silent = heard.get(a).map_or(Duration::ZERO, |t| now - *t);
            if silent >= self.settings.stall_after {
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
        let due = self
            .last_turn
            .is_none_or(|t| now - t >= self.settings.heartbeat);
        if due && self.pending.is_empty() && !self.busy {
            self.pending.insert("heartbeat".into());
        }
    }

    /// Starts a turn on the pending triggers, opening a session first when there is
    /// none (the first turn, or after a rotation or a failure).
    fn begin(&mut self, done: mpsc::Sender<Done>) {
        let why: Vec<String> = std::mem::take(&mut self.pending).into_iter().collect();
        self.last_turn = Some(Instant::now());
        let session = match self.session.take() {
            Some(s) => Session::Open(s),
            None => match self.opener() {
                Ok((agent, open)) => {
                    self.agent = Some(agent);
                    self.status.agent.clone_from(&self.agent);
                    Session::New(open)
                }
                Err(e) => {
                    self.status.state = format!("cannot work: {e}");
                    return;
                }
            },
        };
        self.busy = true;
        self.status.state = "thinking".into();
        self.status.why.clone_from(&why);
        let tools: Recent = self
            .tools
            .iter()
            .map(|(t, calls)| (t.clone(), calls.iter().cloned().collect()))
            .collect();
        let summary = self.summary.take();
        let kitchen = Arc::clone(&self.kitchen);
        drop(tokio::spawn(async move {
            let fresh = matches!(session, Session::New(_));
            let out = match session.ready().await {
                Err(e) => Done {
                    session: None,
                    note: Err(e),
                    summary: None,
                },
                Ok(s) => {
                    let digest = kitchen.digest(why, tools).await;
                    let text = match (fresh, summary) {
                        (_, Some(sum)) => format!(
                            "{SYSTEM}\n\nYour state summary before rotation:\n{sum}\n\n{digest}"
                        ),
                        (true, None) => format!("{SYSTEM}\n\n{digest}"),
                        (false, None) => digest,
                    };
                    turn(s, &text).await
                }
            };
            // The actor outlives its turns; if it stopped, nobody needs the result.
            let _sent = done.send(out).await;
        }));
    }

    /// Chef's agent now and the future that opens its session.
    fn opener(&self) -> Result<(Agent, Opening), String> {
        let agent = self.kitchen.agent()?;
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

    fn finished(&mut self, done: Done) {
        self.busy = false;
        self.session = done.session;
        self.status.turns += 1;
        match done.note {
            Ok(note) => self.status.note = Some(note),
            Err(e) => self.status.note = Some(format!("turn failed: {e}")),
        }
        if let Some(s) = done.summary {
            self.status.rotations += 1;
            self.summary = Some(s);
        }
        self.status.state = state_of(self.settings.enabled);
    }
}

/// One open task as Chef reads it: never raw output, only what steering needs.
pub(crate) fn task_view(
    d: &openchef_engine::service::Detail,
    tools: &[String],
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
        "status": t.status.to_string(),
        "reason": t.reason,
        "step": step,
        "elapsed_min": (now - t.created_at).whole_minutes(),
        "attempts": d.attempts.len(),
        "running": running,
        "last_tools": tools,
        "open_findings": open,
        "debate_turns": format!("{}/{}", d.debate_turns.0, d.debate_turns.1),
    })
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

/// One line, at most 120 characters, for the digest.
fn one_line(s: &str) -> String {
    let line = s.lines().next().unwrap_or("");
    line.chars().take(120).collect()
}

/// Sends `text` and waits for the answer; rotates when the context is mostly used.
async fn turn(mut session: Box<dyn DynSession>, text: &str) -> Done {
    let answer = ask(&mut session, text).await;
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

/// One turn: the final text and the context it used.
async fn ask(session: &mut Box<dyn DynSession>, text: &str) -> Result<(String, u64), String> {
    let cancel = CancellationToken::new();
    let mut rx = session
        .turn(TurnInput::text(text), cancel.clone())
        .await
        .map_err(|e| e.to_string())?;
    let deadline = tokio::time::sleep(TURN_LIMIT);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            ev = rx.recv() => match ev.map(|e| e.body) {
                Some(EventBody::TurnCompleted(r)) => {
                    let used = r.usage.input_tokens + r.usage.cache_read_tokens + r.usage.cache_write_tokens;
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
        }
    }
}

/// Chef's agent requests: Chef only reads digests, so its CLI may not run tools.
struct NoTools;

impl openchef_runtime::Approver for NoTools {
    fn approve(
        &self,
        _: openchef_runtime::ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<openchef_runtime::Decision, openchef_runtime::ApproverError>>
    {
        Box::pin(async {
            Ok(openchef_runtime::Decision::deny(
                "Chef answers from the digest; it runs no tools",
            ))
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
    /// Chef's working directory and raw log (`<home>/chef`).
    pub(crate) dir: std::path::PathBuf,
    pub(crate) env: Vec<(String, String)>,
    pub(crate) pools: BTreeMap<String, openchef_config::Pool>,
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
            mode: openchef_core::PermissionMode::Plan,
            deny_rules: openchef_runtime::INVARIANT_DENY_RULES
                .iter()
                .map(|r| (*r).to_owned())
                .collect(),
            ask_rules: Vec::new(),
            web_access: false,
            env: crate::env::session_env(&self.env, self.pools.get(&agent.pool)),
            approver: Arc::new(NoTools),
            ask_user: None,
            log_path: Some(self.dir.join("raw.jsonl")),
            on_spawn: None,
            confine: None,
        })
    }

    fn digest(&self, why: Vec<String>, tools: Recent) -> BoxFuture<'static, String> {
        let service = self.service.get().cloned();
        let quota = self.quota.clone();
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
                        tasks.push(task_view(&d, &calls, now));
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
                        one_line(&format!(
                            "{} task {} {}: {}",
                            a.id, a.task_id, a.kind, a.summary
                        ))
                    })
                    .collect();
            }
            let pools = quota
                .report(false)
                .await
                .map_or_else(|_| Vec::new(), |r| r.pools.iter().map(pool_view).collect());
            digest(&why, &tasks, &pools, &pending)
        })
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
        enabled: s.enabled,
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
    }
}

/// `chef/status` and `chef/set`.
pub(crate) fn chef_methods(chef: Chef) -> HashMap<String, crate::Method> {
    use openchef_api::{ChefSetParams, METHOD_CHEF_SET, METHOD_CHEF_STATUS};

    use crate::tasks::{decode_required, encode};

    let mut methods: HashMap<String, crate::Method> = HashMap::new();
    let c = chef.clone();
    methods.insert(
        METHOD_CHEF_STATUS.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let c = c.clone();
            Box::pin(async move { encode(&to_wire(c.status().await)) })
        }),
    );
    methods.insert(
        METHOD_CHEF_SET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let c = chef.clone();
            Box::pin(async move {
                let p: ChefSetParams = decode_required(params)?;
                encode(&to_wire(c.enable(p.on).await))
            })
        }),
    );
    methods
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, reason = "tests")]

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use openchef_core::{Effort, TaskId};
    use openchef_engine::{Agent, DynRuntime, Event, EventKind, Runtimes, Sink};
    use openchef_fake::{FakeRuntime, Turn};
    use openchef_runtime::{BoxFuture, SessionSpec, Usage};

    use super::{Chef, ChefTap, Kitchen, NoTools, ROTATE_AT, Recent, Settings, Status};

    /// Records every digest's triggers; the digest text names them.
    struct TestKitchen {
        dir: tempfile::TempDir,
        whys: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl Kitchen for TestKitchen {
        fn agent(&self) -> Result<Agent, String> {
            Ok(Agent {
                name: "chef".into(),
                runtime: "claude".into(),
                model: Some("opus".into()),
                pool: "claude-max".into(),
                effort: Some(Effort::Medium),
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
    }

    struct Rig {
        chef: Chef,
        fake: FakeRuntime,
        whys: Arc<Mutex<Vec<Vec<String>>>>,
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
        let kitchen = TestKitchen {
            dir: tempfile::tempdir().unwrap(),
            whys: Arc::clone(&whys),
        };
        Rig {
            chef: Chef::start(Arc::new(kitchen), runtimes, settings),
            fake,
            whys,
            task: TaskId::generate().unwrap(),
        }
    }

    fn settings(heartbeat: u64, stall_after: u64) -> Settings {
        Settings {
            enabled: true,
            heartbeat: Duration::from_secs(heartbeat),
            stall_after: Duration::from_secs(stall_after),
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

    /// `/chef off` stops digests at once; on brings them back.
    #[tokio::test(flavor = "multi_thread")]
    async fn off_means_no_turns() {
        let r = rig(settings(60, 60));
        r.fake.push([Turn::completed("back")]);
        assert_eq!(r.chef.enable(false).await.state, "off");
        r.publish(EventKind::StepStarted, None);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(r.chef.status().await.turns, 0);
        r.chef.enable(true).await;
        r.publish(EventKind::StepFinished, None);
        r.until("a turn after on", |s| s.turns == 1).await;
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
        };
        let view = super::task_view(&d, &["Bash:cargo test".into()], now);
        assert_eq!(view["step"], "1/1 Add login");
        assert_eq!(view["elapsed_min"], 10);
        assert_eq!(view["last_tools"][0], "Bash:cargo test");
        let text = super::digest(&["stall: x".into()], &[view], &[], &[]);
        assert!(text.starts_with("Digest — stall: x\n"), "{text}");
        assert!(text.contains(t.id.as_str()) && !text.contains("a very long prompt"));
    }
}
