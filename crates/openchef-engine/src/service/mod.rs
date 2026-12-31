//! OpenChef's application layer, ported from Go `internal/service`: it turns user
//! requests (run, cancel, retry, watch) into store transitions and engine runs, resumes
//! work after a daemon restart, and wakes tasks parked in `waiting_quota` when their
//! quota resets. The daemon's API handlers and the TUI call it; it knows nothing about
//! sockets or terminals.

mod approvals;
mod chat;
pub use chat::{ANSWER_LEN, ANSWERS, MAX_NAME};
mod create;
mod events;
mod finish;
mod gc;
pub use gc::{GcOptions, GcReport};
mod inner;
mod plans;
mod report;

use inner::{commit_hooks, leftovers_killed, trimmed};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

pub use approvals::{AskRequest, Notify, OVERRULED, OverruleWindow};
pub use events::{EventLog, OnFail, SUBSCRIBER_BUFFER, Subscription};
use openchef_core::StateMachine as _;
use openchef_core::{
    Approval, Attempt, Backend, Importance, Kind, Mode, PermissionMode, Step, StepStatus, Task,
    TaskId, TaskStatus, Workspace,
};
use openchef_gitws::{Repo, Tracked};
use openchef_store::{Store, TaskChange, TaskFilter};
pub use report::{
    ANSWER, Assumptions, AwayQuestion, ChefMoveLine, DeferredItem, DeferredState, EXCERPT,
    Failover, FinalAnswer, FindingLine, Granted, Merge, QuotaWait, Report, StepAnswer, StepLine,
    Verification, cut, deferred_state, excerpt, hooks_note,
};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::engine::{Clock, Config, Engine};
use crate::events::{Event, EventKind, Sink};
use crate::plan::Plan;

/// How `openchef merge` went.
pub use finish::MergePart;
pub use openchef_gitws::Merged;

/// Returns a repository's default permission mode (its settings' `defaultMode`).
pub type DefaultPermissions = Arc<dyn Fn(&Path) -> Result<PermissionMode, String> + Send + Sync>;

/// Why a service request failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The request cannot be carried out as given.
    #[error("{0}")]
    Invalid(String),
    /// A store operation failed.
    #[error("service: {0}")]
    Store(#[from] openchef_store::Error),
    /// The engine could not be built.
    #[error("service: {0}")]
    Engine(#[from] crate::engine::Error),
    /// The event log could not be read.
    #[error("service: event log: {0}")]
    EventLog(String),
    /// `stop` returned while engine runs were still stopping.
    #[error("service: engine runs did not stop in time")]
    StopTimeout,
    /// A request was already settled (by the user, a timeout or the daemon) when
    /// another decision arrived.
    #[error("request {id} was already {status}")]
    Settled {
        /// The request.
        id: i64,
        /// How it was settled.
        status: openchef_core::ApprovalStatus,
    },
    /// The agent stopped waiting; the request was withdrawn.
    #[error("service: request {0} withdrawn")]
    Withdrawn(i64),
    /// The service is stopping; the request stays pending for the next start to expire.
    #[error("service: stopping")]
    Stopping,
}

/// What the service needs.
pub struct Deps {
    /// The engine's configuration; its sink is replaced by the service's event log.
    pub engine: Config,
    /// `~/.openchef/sessions`; each task's `events.jsonl` lives below it.
    pub event_dir: PathBuf,
    /// A repository's default permission mode; `None` means manual.
    pub default_permissions: Option<DefaultPermissions>,
    /// Operational problems (event log writes, leftover processes that could not be
    /// stopped); `None` drops them.
    pub on_fail: Option<OnFail>,
    /// How long a request waits for the user; `None` is `APPROVAL_TIMEOUT` (§9.2).
    pub approval_timeout: Option<Duration>,
    /// How long Chef has for a request routed to it before the user gets it (D-046);
    /// `None` is [`CHEF_WINDOW`].
    pub chef_window: Option<Duration>,
    /// Tells the user a request waits while nobody watches its task.
    pub notify: Option<Notify>,
    /// Sees every engine event before the event log (quota tracking).
    pub tap: Option<Arc<dyn Sink>>,
    /// Whether this machine can sandbox, checked before a sandboxed task is accepted:
    /// `--sandbox` fails closed (§21.3). `None` refuses every sandboxed task.
    pub sandbox_check: Option<SandboxCheck>,
}

/// Checks that the OS sandbox applies here; the error says why not.
pub type SandboxCheck = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

impl std::fmt::Debug for Deps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deps")
            .field("engine", &self.engine)
            .field("event_dir", &self.event_dir)
            .finish_non_exhaustive()
    }
}

/// A request to start a single-step task (`openchef run`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent choices of one request"
)]
pub struct RunRequest {
    /// What to do.
    pub prompt: String,
    /// Any directory inside the user's repository.
    pub dir: PathBuf,
    /// The verification command; `None` accepts the step on completion.
    pub verify: Option<String>,
    /// Pins an agent; `None` lets the router choose.
    pub agent: Option<String>,
    /// The model Chef chose, as `runtime:model` (D-092); `None` keeps the agent's.
    pub model: Option<String>,
    /// `agent` and `model` are Chef's choice, not the user's (D-108).
    pub chef_pick: bool,
    /// What the work needs its agent to take in beyond text (D-096).
    pub needs: Vec<openchef_core::Capability>,
    /// A pipeline planned by a council (D-101); a run has no plan and ignores it.
    pub council: bool,
    /// Defaults to normal.
    pub importance: Option<Importance>,
    /// The task's permission mode; `None` uses the repository's default.
    /// `bypassPermissions` is accepted only here, asked for per task, never as a default
    /// (§9.3).
    pub permissions: Option<PermissionMode>,
    /// Runs the agents and verification inside OpenChef's OS sandbox (§21.3).
    pub sandbox: bool,
    /// The workspace mode; `None` is isolated. `team` is for pipelines only (§8.1).
    pub mode: Option<Mode>,
    /// After plan approval nothing waits for a person (D-044).
    pub unattended: bool,
    /// The conversation Chef starts it from (#446).
    pub conversation: Option<i64>,
    /// The branch the work begins on and lands on (D-110); `None` is the one open then.
    pub base_branch: Option<String>,
}

/// How Chef has a stopped task tried again (D-108).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rescue {
    /// What the next agent must know or do otherwise.
    pub advice: String,
    /// The agent that goes on and, with it, the model as `runtime:model`; `None` keeps
    /// the task's.
    pub pick: Option<(String, Option<String>)>,
    /// The command that takes the place of the check the task stopped on, when that check
    /// itself is wrong (#627).
    pub verify: Option<String>,
}

/// Where an admitted request works, before a folder gets its shadow (D-049).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Located {
    /// A git repository's root.
    Git(PathBuf),
    /// A folder outside any repository.
    Folder(PathBuf),
}

impl Located {
    fn root(&self) -> &Path {
        match self {
            Self::Git(p) | Self::Folder(p) => p,
        }
    }
}

/// A folder request between its "one active task per folder" check and its task row
/// (#206). Its shadow baseline can take minutes; while it holds this, no other request
/// claims the folder or one around it. Dropping it (row written or request refused)
/// frees the folder for the store's check alone.
struct Admission<'a> {
    inner: &'a Inner,
    id: TaskId,
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        let _freed = self.inner.state().admitting.remove(&self.id);
    }
}

/// The refusal of a folder that task `id` works in, at or around `folder`.
fn folder_busy(id: &TaskId, folder: &Path) -> Error {
    Error::Invalid(format!(
        "task {id} is working in {}; wait for it or cancel it (two tasks in one folder would take, and undo, each other's changes; in a git repository tasks run side by side)",
        folder.display()
    ))
}

/// `p` without the verbatim prefix `canonicalize` gives on Windows (`\\?\C:\x` is
/// `C:\x`, `\\?\UNC\host\share` is `\\host\share`): agents, tools and the user's own
/// rules use the plain spelling.
fn plain_path(p: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return p;
    }
    let text = p.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        Some(_) | None => p,
    }
}

/// What `undo` did (D-049).
#[derive(Debug, Clone, PartialEq)]
pub struct Undone {
    /// The task.
    pub task: Task,
    /// The commit that keeps the folder as it was just before the undo.
    pub saved: String,
    /// A command that brings that state back.
    pub recover: String,
}

/// Everything known about one task.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    /// The task.
    pub task: Task,
    /// Its steps.
    pub steps: Vec<Step>,
    /// Its attempts.
    pub attempts: Vec<Attempt>,
    /// Its review findings, every round, in step and round order.
    pub findings: Vec<openchef_store::FindingRow>,
    /// Debate turns spent and the budget (§7.5, D-040).
    pub debate_turns: (u32, u32),
    /// An engine run is in progress in this daemon.
    pub driving: bool,
    /// What Chef did to the task and why (D-046).
    pub chef: Vec<openchef_store::ChefActionRow>,
}

#[derive(Default)]
struct State {
    running: HashMap<TaskId, CancellationToken>,
    /// Tasks to run once more when their run ends: it was asked for while they ran.
    again: std::collections::HashSet<TaskId>,
    /// Pipelines whose plan runs without waiting for approval (`pipeline --yes`).
    auto_approve: std::collections::HashSet<TaskId>,
    /// Wake-ups of `waiting_quota` tasks: a generation, so a replaced timer is ignored.
    timers: HashMap<TaskId, (u64, CancellationToken)>,
    next_timer: u64,
    stopped: bool,
    /// Who waits for which approval request; a decision is sent once.
    waiting: HashMap<i64, tokio::sync::oneshot::Sender<Approval>>,
    /// Requests Chef allowed that the user may still stop (D-068).
    held: HashMap<i64, approvals::Held>,
    /// The final state (its time) each unattended task last notified the user of, so
    /// one final state is told once (§21.4).
    notified: HashMap<TaskId, OffsetDateTime>,
    /// Folders of requests being admitted, by request (#206): see [`Admission`].
    admitting: HashMap<TaskId, PathBuf>,
}

struct Inner {
    store: Store,
    engine: Engine,
    events: Arc<EventLog>,
    /// The engine's sink: the tap, then the event log. Status changes made here go
    /// through it as the engine's do, so the daemon's taps see them (#245).
    sink: Arc<dyn Sink>,
    now: Option<Clock>,
    sandbox_check: Option<SandboxCheck>,
    default_permissions: Option<DefaultPermissions>,
    approval_timeout: Duration,
    chef_window: Duration,
    notify: Option<Notify>,
    /// Fires when the service stops.
    life: CancellationToken,
    tracker: TaskTracker,
    /// A small leaf value, never held across `.await` (D-030).
    state: Mutex<State>,
    /// Orders a request's events by its lifecycle (#71): held from writing a request or
    /// decision to the store until its event is published, so `approval_requested`
    /// always reaches viewers before the request's `approval_decided`. Handing a
    /// request from Chef to the user takes it too, so Chef never decides one that is
    /// the user's already (D-046).
    announce: tokio::sync::Mutex<()>,
    /// Bumped when Chef stops deciding (it cannot work): every request
    /// waiting for Chef goes to the user at once (D-046).
    chef_gone: tokio::sync::watch::Sender<u64>,
    /// How long the user may stop what Chef allows; unset holds nothing (D-068).
    overrule: std::sync::OnceLock<OverruleWindow>,
    /// Where operational problems go (`Deps::on_fail`).
    on_fail: OnFail,
}

/// What a folder task's shadow leaves out, for `status` and `undo` (D-049, #105): files
/// the folder's `.gitignore` ignores and OpenChef's default excludes. A change to the
/// ignore rules themselves is tracked.
#[must_use]
pub fn untracked_note() -> String {
    format!(
        "not tracked: files .gitignore ignores, and {}; changes to them are neither reviewed nor undone",
        openchef_gitws::DEFAULT_EXCLUDES.join(" ")
    )
}

/// What `undo` gives back and what it cannot (#105).
pub const UNDO_NOTE: &str = "undo restores file contents and permissions, not owners, timestamps, Windows ACLs, alternate data streams or hard links";

/// How long Chef has for a request routed to it, by default (`[chef] decide_within`).
pub const CHEF_WINDOW: Duration = Duration::from_secs(60);

/// How the note of a done task starts when Chef judged that its goal was not reached
/// (D-137).
pub const GOAL_MISSED: &str = "goal not reached";

/// Runs tasks. Cheap to clone; methods are safe for concurrent use.
#[derive(Clone)]
pub struct Service {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service").finish_non_exhaustive()
    }
}

/// The first line of `prompt`, cut to 72 characters (a commit subject).
#[must_use]
pub fn title(prompt: &str) -> String {
    let line = prompt.lines().next().unwrap_or("").trim();
    if line.chars().count() <= 72 {
        return line.to_owned();
    }
    let cut: String = line.chars().take(71).collect();
    format!("{}…", cut.trim_end())
}

/// Delivers every event to a tap, then to the event log.
struct Tee(Arc<dyn Sink>, Arc<EventLog>);

impl Sink for Tee {
    fn publish(&self, event: Event) {
        self.0.publish(event.clone());
        self.1.publish(event);
    }
}

impl Service {
    /// Builds a service; call [`Service::start`] to resume earlier work.
    ///
    /// # Errors
    ///
    /// When the engine configuration is unusable.
    pub fn new(deps: Deps) -> Result<Self, Error> {
        let on_fail: OnFail = deps.on_fail.unwrap_or_else(|| Arc::new(|_| {}));
        let events = Arc::new(EventLog::new(deps.event_dir, on_fail.clone()));
        let mut cfg = deps.engine;
        cfg.sink = match deps.tap {
            Some(tap) => Arc::new(Tee(tap, events.clone())),
            None => events.clone(),
        };
        let now = cfg.now.clone();
        let store = cfg.store.clone();
        let sink = cfg.sink.clone();
        let engine = Engine::new(cfg)?;
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                engine,
                events,
                sink,
                now,
                default_permissions: deps.default_permissions,
                approval_timeout: deps
                    .approval_timeout
                    .unwrap_or(openchef_core::APPROVAL_TIMEOUT),
                chef_window: deps.chef_window.unwrap_or(CHEF_WINDOW),
                notify: deps.notify,
                sandbox_check: deps.sandbox_check,
                life: CancellationToken::new(),
                tracker: TaskTracker::new(),
                state: Mutex::new(State::default()),
                announce: tokio::sync::Mutex::new(()),
                chef_gone: tokio::sync::watch::Sender::new(0),
                overrule: std::sync::OnceLock::new(),
                on_fail,
            }),
        })
    }

    /// Recovers after a daemon restart (§5.3): kills processes left by the previous
    /// daemon, resumes running tasks and schedules `waiting_quota` ones. Returns how
    /// many leftover processes were killed.
    ///
    /// # Errors
    ///
    /// When the store cannot be read.
    pub async fn start(&self) -> Result<usize, Error> {
        self.expire_stale().await?;
        let killed = leftovers_killed(
            self.inner.engine.kill_leftovers().await,
            &self.inner.on_fail,
        );
        let active = self
            .inner
            .store
            .tasks(TaskFilter {
                active: true,
                limit: None,
            })
            .await?;
        for t in active {
            match t.status {
                // A task stopped during its integration audit audits again (D-042).
                TaskStatus::Planning | TaskStatus::Running | TaskStatus::Reviewing => {
                    self.inner.drive(&t.id);
                }
                TaskStatus::WaitingQuota => self.inner.schedule(&t.id, t.resume_at),
                // Awaiting approval and needs_attention wait for the user.
                TaskStatus::AwaitingApproval
                | TaskStatus::NeedsAttention
                | TaskStatus::Done
                | TaskStatus::Failed
                | TaskStatus::Cancelled => {}
            }
        }
        Ok(killed)
    }

    /// Cancelled when the service stops: background work tied to it ends then.
    #[must_use]
    pub fn stopping(&self) -> CancellationToken {
        self.inner.life.clone()
    }

    /// Ends every engine run, leaving tasks for recovery on the next start (§5.4), and
    /// waits for them up to `timeout`.
    ///
    /// # Errors
    ///
    /// [`Error::StopTimeout`] when runs were still stopping.
    pub async fn stop(&self, timeout: Duration) -> Result<(), Error> {
        self.inner.life.cancel();
        {
            let mut st = self.inner.state();
            st.stopped = true;
            for (_, (_, t)) in st.timers.drain() {
                t.cancel();
            }
            for t in st.running.values() {
                t.cancel();
            }
        }
        self.inner.tracker.close();
        let waited = tokio::time::timeout(timeout, self.inner.tracker.wait()).await;
        self.inner.events.close();
        waited.map_err(|_| Error::StopTimeout)
    }

    /// A council task's plans (D-101) in letter order; empty without a council.
    ///
    /// # Errors
    ///
    /// When the store fails.
    pub async fn council(&self, id: &TaskId) -> Result<Vec<openchef_store::CouncilPlan>, Error> {
        Ok(self.inner.store.council(id).await?)
    }

    /// A task's detail.
    ///
    /// # Errors
    ///
    /// When the task does not exist or the store fails.
    pub async fn get(&self, id: &TaskId) -> Result<Detail, Error> {
        let task = self.inner.store.task(id).await?;
        let steps = self.inner.store.steps(id).await?;
        let attempts = self.inner.store.attempts(id).await?;
        let findings = self.inner.store.findings(id).await?;
        let spent = self.inner.store.debate_turns(id).await?;
        let budget = self.inner.engine.cfg.debate.budget(steps.len());
        let driving = self.inner.state().running.contains_key(id);
        let chef = self.inner.store.chef_actions(id).await?;
        Ok(Detail {
            task,
            steps,
            attempts,
            findings,
            debate_turns: (spent, budget),
            driving,
            chef,
        })
    }

    /// What the task did, for the user coming back (§21.4), from the store and the
    /// event log only.
    ///
    /// # Errors
    ///
    /// When the task does not exist, the store fails or the log cannot be read.
    pub async fn report(&self, id: &TaskId) -> Result<Report, Error> {
        self.inner.report(id).await
    }

    /// What the task changed, as a patch (#601): the commits of its finished steps;
    /// empty when it changed no file.
    ///
    /// # Errors
    ///
    /// When the task does not exist, its changes are not tracked or no longer kept, or
    /// git fails.
    pub async fn diff(&self, id: &TaskId) -> Result<String, Error> {
        self.inner.diff(id).await
    }

    /// Tasks, newest first.
    ///
    /// # Errors
    ///
    /// When the store fails.
    pub async fn list(&self, filter: TaskFilter) -> Result<Vec<Task>, Error> {
        Ok(self.inner.store.tasks(filter).await?)
    }

    /// The folders tasks ran in or the user talked to Chef about, most recently used
    /// first (D-053, #458).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn folders(&self, limit: u32) -> Result<Vec<openchef_store::FolderRow>, Error> {
        Ok(self.inner.store.folders(limit).await?)
    }

    /// Moves a task to cancelled and stops its engine run. The store transition comes
    /// first, so nothing the engine does afterwards is authorized (D-018). A task
    /// finishing a deferred request (R7.2) only stops that: it returns to the status it
    /// had before.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the task already ended.
    pub async fn cancel(&self, id: &TaskId) -> Result<Task, Error> {
        self.cancel_by(id, "cancelled by the user").await
    }

    /// [`Service::cancel`] with the reason the task shows, so a cancel by Chef is not
    /// reported as the user's (#246).
    ///
    /// # Errors
    ///
    /// As [`Service::cancel`].
    pub async fn cancel_by(&self, id: &TaskId, reason: &str) -> Result<Task, Error> {
        loop {
            let t = self.inner.store.task(id).await?;
            if t.status.is_terminal() {
                return Err(Error::Invalid(format!("task {id} is already {}", t.status)));
            }
            if let Some(r) = self.inner.store.queued_resume(id).await? {
                match self.cancel_deferred(&t, &r, reason).await {
                    Err(Error::Store(e)) if e.is_conflict() => continue, // the engine moved it
                    // The turn ended first; cancelling now would cancel the whole task.
                    Err(Error::Store(e)) if e.is_not_found() => {
                        return Err(Error::Invalid(format!(
                            "deferred request {} of task {id} has finished already",
                            r.approval.id
                        )));
                    }
                    got => return got,
                }
            }
            let change = TaskChange {
                reason: Some(reason.to_owned()),
                ..TaskChange::default()
            };
            let got = match self
                .inner
                .store
                .transition_task(id, t.status, TaskStatus::Cancelled, change)
                .await
            {
                Ok(t) => t,
                Err(e) if e.is_conflict() => continue, // the engine moved it; cancel from there
                Err(e) => return Err(e.into()),
            };
            let driving = {
                let mut st = self.inner.state();
                if let Some((_, timer)) = st.timers.remove(id) {
                    timer.cancel();
                }
                st.running.get(id).inspect(|t| t.cancel()).is_some()
            };
            self.inner.status_event(
                id,
                TaskStatus::Cancelled,
                got.reason.as_deref().unwrap_or(""),
            );
            if !driving {
                self.inner.events.close_task(id); // a driven task's log closes when its run ends
            }
            return Ok(got);
        }
    }

    /// Stops a task's deferred turn: the task returns to its status before the turn,
    /// the request stays approved, and its turn is not run again. `reason` says who
    /// cancelled ("cancelled by the user", "cancelled by Chef: …").
    async fn cancel_deferred(
        &self,
        t: &Task,
        r: &openchef_store::Resume,
        reason: &str,
    ) -> Result<Task, Error> {
        let got = self
            .inner
            .store
            .end_resume(&t.id, t.status, openchef_store::ResumeEnd::Cancelled)
            .await?;
        let driving = {
            let mut st = self.inner.state();
            if let Some((_, timer)) = st.timers.remove(&t.id) {
                timer.cancel();
            }
            st.running.get(&t.id).inspect(|t| t.cancel()).is_some()
        };
        let why = format!("deferred request {} {reason}", r.approval.id);
        let mut ev = Event::new(&t.id, self.inner.now(), EventKind::DeferredFinished);
        ev.status = Some("cancelled".to_owned());
        ev.message = Some(why.clone());
        ev.approval = Some(r.approval.clone());
        self.inner.sink.publish(ev);
        self.inner.status_event(&t.id, got.status, &why);
        if !driving && got.status.is_terminal() {
            self.inner.events.close_task(&t.id);
        }
        Ok(got)
    }

    /// Restarts a task that needs attention or waits for quota (`openchef retry`).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a task in any other status.
    pub async fn retry(&self, id: &TaskId) -> Result<Task, Error> {
        self.retry_as(id, None).await
    }

    /// As [`Service::retry`], by Chef (D-108): the step goes on from the work as it is,
    /// with Chef's advice and, when it names one, on another agent.
    ///
    /// # Errors
    ///
    /// As [`Service::retry`], and for an agent the user's pin or its pool refuses.
    pub async fn rescue(&self, id: &TaskId, r: Rescue) -> Result<Task, Error> {
        self.retry_as(id, Some(r)).await
    }

    async fn retry_as(&self, id: &TaskId, rescue: Option<Rescue>) -> Result<Task, Error> {
        let t = self.inner.store.task(id).await?;
        if !matches!(
            t.status,
            TaskStatus::NeedsAttention | TaskStatus::WaitingQuota
        ) {
            return Err(Error::Invalid(format!(
                "task {id} is {}; only tasks that need attention or wait for quota can be retried",
                t.status
            )));
        }
        let by = if rescue.is_some() {
            "retried by Chef"
        } else {
            "retried by the user"
        };
        if let Some(r) = rescue {
            self.prepare_rescue(&t, r).await?;
        }
        let to = self.inner.resume_status(&t).await?;
        let got = self
            .inner
            .store
            .transition_task(id, t.status, to, TaskChange::default())
            .await?;
        if let Some((_, timer)) = self.inner.state().timers.remove(id) {
            timer.cancel();
        }
        self.inner.status_event(id, to, by);
        self.inner.drive(id);
        Ok(got)
    }

    /// Stores Chef's pick for `t` and leaves its advice for the step that stopped. A
    /// refused rescue stores nothing.
    async fn prepare_rescue(&self, t: &Task, r: Rescue) -> Result<(), Error> {
        if let Some((agent, model)) = &r.pick {
            let mut moved = t.clone();
            moved.model_pin.clone_from(model);
            self.inner
                .engine
                .cfg
                .router
                .admit_named(&moved, agent)
                .map_err(|why| Error::Invalid(format!("cannot retry on {agent}: {why}")))?;
        }
        let steps = self.inner.store.steps(&t.id).await?;
        let stopped = steps
            .iter()
            .find(|s| s.status == openchef_core::StepStatus::Failed)
            .or_else(|| {
                steps
                    .iter()
                    .find(|s| s.status != openchef_core::StepStatus::Verified)
            });
        if let Some(new) = &r.verify {
            // With every step verified it stopped on the task's own check.
            let old = stopped.map_or(t.verify.as_deref(), |s| s.verify.as_deref());
            let old = old.ok_or_else(|| {
                Error::Invalid(format!("task {} did not stop on a check to replace", t.id))
            })?;
            let _changed = self.inner.store.replace_verify(&t.id, old, new).await?;
        }
        if let Some((agent, model)) = r.pick {
            // A model names its CLI, so the user's `/model` pin there still wins (#484).
            let agent = model.is_none().then_some(agent);
            self.inner.store.set_chef_pick(&t.id, agent, model).await?;
        }
        if let Some(s) = stopped {
            let why = t.reason.as_deref().unwrap_or("it did not finish");
            self.inner.engine.board.advise(
                &t.id,
                s.index,
                format!(
                    "An earlier attempt at this step stopped: {why}. {}",
                    r.advice
                ),
            );
        }
        Ok(())
    }

    /// Gives a running implementer attempt Chef's order (D-046): its turn loop takes it
    /// at once, interrupting the turn in progress.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the attempt is the task's running implementer here, or
    /// for an unknown agent to reassign to.
    pub async fn steer(
        &self,
        task: &TaskId,
        attempt: i64,
        order: crate::steer::Order,
    ) -> Result<(), Error> {
        if !self.inner.state().running.contains_key(task) {
            return Err(Error::Invalid(format!("task {task} is not running here")));
        }
        let attempts = self.inner.store.attempts(task).await?;
        let a = attempts
            .iter()
            .find(|a| a.id == attempt)
            .ok_or_else(|| Error::Invalid(format!("task {task} has no attempt {attempt}")))?;
        // A planner only moves: it has no work to steer. A council's members plan beside
        // each other, so a silent one is dropped, not moved.
        let takes = match a.role {
            openchef_core::AttemptRole::Implement => true,
            openchef_core::AttemptRole::Plan => {
                matches!(order, crate::steer::Order::Reassign { .. })
                    && !self.inner.store.task(task).await?.council
            }
            openchef_core::AttemptRole::Review
            | openchef_core::AttemptRole::Council
            | openchef_core::AttemptRole::Arbiter
            | openchef_core::AttemptRole::Audit => false,
        };
        if a.status != openchef_core::AttemptStatus::Running || !takes {
            return Err(Error::Invalid(format!(
                "attempt {attempt} cannot take this order ({} {}): message, restart and \
                 reassign reach a running implementer, reassign also a running planner",
                a.role, a.status
            )));
        }
        let mut order = order;
        if let crate::steer::Order::Reassign { agent, model, .. } = &mut order {
            let mut t = self.inner.store.task(task).await?;
            t.model_pin.clone_from(model);
            let admitted = self
                .inner
                .engine
                .cfg
                .router
                .admit_named(&t, agent)
                .map_err(|why| Error::Invalid(format!("cannot reassign to {agent}: {why}")))?;
            // The router applied Chef's model where it may (D-092): the agent's model now.
            let chosen = model
                .as_deref()
                .and_then(|m| m.split_once(':'))
                .map(|(_, m)| m.to_owned());
            *model = chosen.filter(|m| admitted.model.as_deref() == Some(m.as_str()));
        }
        if !self.inner.engine.board.post(attempt, order) {
            return Err(Error::Invalid(format!(
                "attempt {attempt} has finished its work (it is in review)"
            )));
        }
        Ok(())
    }

    /// Keeps a change the user made to the request with the task (D-111): every later
    /// step, reviewer, arbiter and the audit is told, and each implementer at work gets it
    /// now. Returns how many did.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty change or a task that is over, or the store's error.
    pub async fn change_request(&self, id: &TaskId, change: &str) -> Result<usize, Error> {
        let change = change.split_whitespace().collect::<Vec<_>>().join(" ");
        if change.is_empty() {
            return Err(Error::Invalid("the change is empty".into()));
        }
        let store = &self.inner.store;
        if !store
            .amend_request(id, crate::prompts::CHANGES, format!("\n- {change}"))
            .await?
        {
            let t = store.task(id).await?;
            return Err(Error::Invalid(format!(
                "task {id} is {}; start a new task for the change",
                t.status
            )));
        }
        let mut ev = Event::new(id, self.inner.now(), EventKind::Notice);
        ev.message = Some(format!("the user changed the request: {change}"));
        self.inner.sink.publish(ev);
        let mut told = 0;
        for a in store.attempts(id).await?.iter().filter(|a| {
            a.status == openchef_core::AttemptStatus::Running
                && a.role == openchef_core::AttemptRole::Implement
        }) {
            let order = crate::steer::Order::Message(format!("the user now wants: {change}"));
            // An attempt in review takes no order; its reviewer reads the task.
            told += usize::from(self.inner.engine.board.post(a.id, order));
        }
        Ok(told)
    }

    /// Leaves a notice on `task` in its event log, for the user and Chef (#586).
    pub fn notice(&self, task: &TaskId, message: String) {
        let mut ev = Event::new(task, self.inner.now(), EventKind::Notice);
        ev.message = Some(message);
        self.inner.sink.publish(ev);
    }

    /// Moves a task that runs on the host into the OS sandbox (D-085), from its running
    /// sessions on: each running implementer resumes its session confined, and every
    /// later session and check of the task is confined too. One way: nothing moves a
    /// task back. `false` when the task already was in the sandbox or is finished.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when this machine cannot sandbox (a sandboxed task is never
    /// run unconfined), or the store's error.
    pub async fn sandbox_task(&self, task: &TaskId, reason: &str) -> Result<bool, Error> {
        let Some(check) = &self.inner.sandbox_check else {
            return Err(Error::Invalid("this daemon cannot sandbox tasks".into()));
        };
        check()
            .map_err(|why| Error::Invalid(format!("the sandbox is not available here: {why}")))?;
        let t = self.inner.store.task(task).await?;
        self.inner.can_bound(t.workspace, &t.repo_root)?;
        if !self.inner.store.sandbox_task(task).await? {
            return Ok(false);
        }
        let attempts = self.inner.store.attempts(task).await?;
        for a in attempts.iter().filter(|a| {
            a.status == openchef_core::AttemptStatus::Running
                && a.role == openchef_core::AttemptRole::Implement
        }) {
            // The one order an attempt in review takes too: its session is still open.
            let _posted = self
                .inner
                .engine
                .board
                .post(a.id, crate::steer::Order::Confine(reason.to_owned()));
        }
        let mut ev = Event::new(task, self.inner.now(), EventKind::Notice);
        ev.message = Some(format!("moved into the sandbox: {reason}"));
        self.inner.sink.publish(ev);
        Ok(true)
    }

    /// The agent of `runtime` the router picks now for `attempt`'s step, for Chef's
    /// `reassign` by runtime (D-069).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an unknown attempt or step, or with the router's reason
    /// when no agent of `runtime` may take the step.
    pub async fn route_runtime(
        &self,
        task: &TaskId,
        attempt: i64,
        runtime: &str,
    ) -> Result<String, Error> {
        let attempts = self.inner.store.attempts(task).await?;
        let a = attempts
            .iter()
            .find(|a| a.id == attempt)
            .ok_or_else(|| Error::Invalid(format!("task {task} has no attempt {attempt}")))?;
        let t = self.inner.store.task(task).await?;
        let mut steps = self.inner.store.steps(task).await?;
        steps.push(crate::planning::planning_step(&t, self.inner.now()));
        let step = steps
            .iter()
            .find(|s| s.index == a.step_index)
            .ok_or_else(|| Error::Invalid(format!("attempt {attempt} has no step")))?;
        self.inner
            .engine
            .cfg
            .router
            .route_runtime(&t, step, runtime)
            .map(|agent| agent.name)
            .map_err(|e| Error::Invalid(e.reason))
    }

    /// The attempts of `task` whose agent finished a turn.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn worked_attempts(&self, task: &TaskId) -> Result<Vec<i64>, Error> {
        Ok(self.inner.store.worked_attempts(task).await?)
    }

    /// Who does `task`'s work now in place of the agent or model Chef chose for it, and
    /// why (D-108); `None` when the pick holds.
    #[must_use]
    pub fn stands_in(&self, task: &Task) -> Option<(crate::router::Agent, String)> {
        let step = crate::planning::planning_step(task, self.inner.now());
        self.inner.engine.cfg.router.stands_in(task, &step)
    }

    /// Chef read a done task's result and its goal was not reached (D-137): the task says
    /// so beside its status, with why.
    ///
    /// # Errors
    ///
    /// When the task is not done.
    pub async fn goal_missed(&self, task: &TaskId, why: &str) -> Result<Task, Error> {
        let note = format!("{GOAL_MISSED}: {why}");
        Ok(self.inner.store.note_done(task, &note).await?)
    }

    /// Records what Chef did to a task and why, for `status`, the report and the
    /// task's viewers (D-046). The event goes out even when the record fails.
    ///
    /// # Errors
    ///
    /// When the record could not be stored.
    pub async fn chef_action(
        &self,
        task: &TaskId,
        agent: &str,
        tool: &str,
        message: &str,
    ) -> Result<(), Error> {
        let at = self.inner.now();
        let mut ev = Event::new(task, at, EventKind::ChefAction);
        ev.agent = Some(agent.to_owned());
        ev.status = Some(tool.to_owned());
        ev.message = Some(message.to_owned());
        self.inner.sink.publish(ev);
        let row = openchef_store::ChefActionRow {
            at,
            agent: agent.to_owned(),
            tool: tool.to_owned(),
            message: message.to_owned(),
        };
        Ok(self.inner.store.record_chef_action(task, row).await?)
    }

    /// Records one of Chef's moves between agents (D-062, D-063), for the reports of the
    /// tasks running meanwhile (#167).
    ///
    /// # Errors
    ///
    /// When the record could not be stored.
    pub async fn chef_moved(
        &self,
        kind: openchef_core::ChefMoveKind,
        from: &str,
        to: &str,
        why: &str,
    ) -> Result<(), Error> {
        let m = openchef_store::ChefMove {
            at: self.inner.now(),
            kind,
            from: from.to_owned(),
            to: to.to_owned(),
            why: why.to_owned(),
        };
        Ok(self.inner.store.record_chef_move(m).await?)
    }

    /// The task's past events (with `replay`) and a subscription to new ones. Call
    /// [`Service::unwatch`] when done.
    ///
    /// # Errors
    ///
    /// When the task does not exist or its log cannot be read.
    pub async fn watch(
        &self,
        id: &TaskId,
        replay: bool,
    ) -> Result<(Vec<Event>, Subscription), Error> {
        let _exists = self.inner.store.task(id).await?;
        self.inner
            .events
            .subscribe(id, replay)
            .map_err(Error::EventLog)
    }

    /// Ends a subscription from [`Service::watch`].
    pub fn unwatch(&self, sub: &Subscription) {
        self.inner.events.unsubscribe(sub);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::{OnFail, leftovers_killed};
    use crate::engine::Error;

    /// #206: a leftover process that could not be stopped is reported, and recovery
    /// goes on.
    #[test]
    fn leftover_kill_failure_is_reported() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        let on_fail: OnFail = Arc::new(move |m| sink.lock().unwrap().push(m));
        assert_eq!(leftovers_killed(Ok(2), &on_fail), 2);
        assert!(seen.lock().unwrap().is_empty());
        let denied = Error::Session("kill leftover pid 7 of session 3: access denied".into());
        assert_eq!(leftovers_killed(Err(denied), &on_fail), 0);
        let seen = seen.lock().unwrap();
        assert!(
            seen.len() == 1
                && seen[0].contains("left by a previous daemon")
                && seen[0].contains("pid 7"),
            "{seen:?}"
        );
    }
}
