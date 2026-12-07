//! OpenChef's application layer, ported from Go `internal/service`: it turns user
//! requests (run, cancel, retry, watch) into store transitions and engine runs, resumes
//! work after a daemon restart, and wakes tasks parked in `waiting_quota` when their
//! quota resets. The daemon's API handlers and the TUI call it; it knows nothing about
//! sockets or terminals.

mod approvals;
mod chat;
mod events;
mod report;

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
    Assumptions, AwayQuestion, ChefMoveLine, DeferredItem, DeferredState, EXCERPT, Failover,
    FinalAnswer, FindingLine, Granted, Merge, QuotaWait, Report, StepLine, Verification,
    deferred_state, excerpt,
};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::engine::{Clock, Config, Engine};
use crate::events::{Event, EventKind, Sink};
use crate::plan::Plan;

/// How `openchef merge` went.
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
pub struct RunRequest {
    /// What to do.
    pub prompt: String,
    /// Any directory inside the user's repository.
    pub dir: PathBuf,
    /// The verification command; `None` accepts the step on completion.
    pub verify: Option<String>,
    /// Pins an agent; `None` lets the router choose.
    pub agent: Option<String>,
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
        "task {id} is working in {}; wait for it or cancel it (two tasks in one folder would take, and undo, each other's changes)",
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

    /// Creates a run task and starts it.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an empty prompt, a directory outside a repository or a
    /// refused permission mode.
    pub async fn run(&self, req: RunRequest) -> Result<Task, Error> {
        self.create(req, Kind::Run, false).await
    }

    /// Creates a pipeline task and starts its planner (§7.5). With `approve`, a valid
    /// plan runs at once instead of waiting in `awaiting_approval` (kept in memory: a
    /// daemon restart leaves the plan for the user).
    ///
    /// # Errors
    ///
    /// As [`Service::run`].
    pub async fn pipeline(&self, req: RunRequest, approve: bool) -> Result<Task, Error> {
        self.create(req, Kind::Pipeline, approve).await
    }

    /// The request's prompt and mode, or why it cannot run at all.
    fn check_request(&self, req: &RunRequest, kind: Kind) -> Result<(String, Mode), Error> {
        let prompt = req.prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err(Error::Invalid("empty prompt".into()));
        }
        if req.sandbox {
            // Fail closed: a sandboxed task is refused, never run unconfined.
            let Some(check) = &self.inner.sandbox_check else {
                return Err(Error::Invalid("this daemon cannot sandbox tasks".into()));
            };
            check()
                .map_err(|why| Error::Invalid(format!("--sandbox is not available here: {why}")))?;
        }
        let mode = req.mode.unwrap_or(Mode::Isolated);
        if mode == Mode::Team && kind != Kind::Pipeline {
            return Err(Error::Invalid(
                "team mode runs a plan's steps side by side; use `openchef pipeline --mode team`"
                    .into(),
            ));
        }
        Ok((prompt, mode))
    }

    /// Why `permissions` cannot be used with this request, if they cannot.
    fn check_permissions(
        req: &RunRequest,
        mode: Mode,
        permissions: PermissionMode,
    ) -> Result<(), Error> {
        if mode == Mode::Team && permissions == PermissionMode::BypassPermissions {
            // Team workers share the integration branch's refs; bypass stays in one
            // isolated worktree (§9.3).
            return Err(Error::Invalid(
                "bypassPermissions is only allowed in an isolated worktree".into(),
            ));
        }
        if req.unattended && permissions == PermissionMode::BypassPermissions && !req.sandbox {
            // Nobody watches and nothing asks: only the OS sandbox still bounds it (§9.3).
            return Err(Error::Invalid(
                "bypassPermissions with --unattended needs --sandbox: nothing would stop or ask about anything".into(),
            ));
        }
        Ok(())
    }

    async fn create(&self, req: RunRequest, kind: Kind, approve: bool) -> Result<Task, Error> {
        let (prompt, mode) = self.check_request(&req, kind)?;
        let id = TaskId::generate().map_err(|e| Error::Invalid(e.to_string()))?;
        // Held until the task row is written, so no other request takes the folder.
        let (located, _admission) = self.inner.locate(&id, &req.dir, mode, req.sandbox).await?;
        let root = located.root().to_path_buf();
        let permissions = self.inner.permissions(&root, req.permissions)?;
        Self::check_permissions(&req, mode, permissions)?;
        // Every check is done: only now does a folder get its shadow, so a refused
        // request leaves nothing behind.
        let workspace = self.inner.track(&id, &located, kind).await?;
        let importance = req.importance.unwrap_or(Importance::Normal);
        let now = self.inner.now();
        let task = Task {
            id: id.clone(),
            kind,
            status: kind.initial_status(),
            prompt: prompt.clone(),
            // A pipeline keeps the user's command for its planner and its last check
            // (#287); a run's is on its one step.
            plan_approved_by_user: false,
            verify: match kind {
                Kind::Pipeline => trimmed(req.verify.as_deref()),
                Kind::Run => None,
            },
            repo_root: root,
            workspace,
            base_commit: None,
            mode,
            backend: if req.sandbox {
                Backend::Sandbox
            } else {
                Backend::Local
            },
            importance,
            agent_pin: req.agent.filter(|a| !a.is_empty()),
            unattended: req.unattended,
            permissions,
            branch: None,
            worktree: None,
            resume_at: None,
            reason: None,
            created_at: now,
            updated_at: now,
        };
        let step = Step {
            task_id: id.clone(),
            index: 1,
            title: title(&prompt),
            prompt,
            files: Vec::new(),
            verify: trimmed(req.verify.as_deref()),
            importance,
            status: StepStatus::Pending,
            retries: 0,
            verified_commit: None,
            updated_at: now,
        };
        let steps = match kind {
            Kind::Run => vec![step],
            // A pipeline's steps come from its plan; a --verify becomes the planner's hint.
            Kind::Pipeline => Vec::new(),
        };
        let (task, _) = self
            .inner
            .store
            .create_task(task, steps)
            .await
            .map_err(|e| {
                if workspace != Workspace::Git {
                    crate::engine::remove_shadow(&self.inner.engine.cfg, &id);
                }
                if e.is_invalid() {
                    Error::Invalid(e.to_string())
                } else {
                    Error::Store(e)
                }
            })?;
        if approve {
            let _new = self.inner.state().auto_approve.insert(id.clone());
        }
        self.inner.status_event(&id, task.status, "created");
        self.inner.drive(&id);
        Ok(task)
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

    /// Tasks, newest first.
    ///
    /// # Errors
    ///
    /// When the store fails.
    pub async fn list(&self, filter: TaskFilter) -> Result<Vec<Task>, Error> {
        Ok(self.inner.store.tasks(filter).await?)
    }

    /// The folders tasks ran in, most recently used first (D-053).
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
                match self.cancel_deferred(&t, &r).await {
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
    /// the request stays approved, and its turn is not run again.
    async fn cancel_deferred(&self, t: &Task, r: &openchef_store::Resume) -> Result<Task, Error> {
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
        let why = format!("deferred request {} cancelled by the user", r.approval.id);
        let mut ev = Event::new(&t.id, self.inner.now(), EventKind::DeferredFinished);
        ev.status = Some("cancelled".to_owned());
        ev.message = Some(why.clone());
        ev.approval = Some(r.approval.clone());
        self.inner.events.publish(ev);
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
        let to = self.inner.resume_status(&t).await?;
        let got = self
            .inner
            .store
            .transition_task(id, t.status, to, TaskChange::default())
            .await?;
        if let Some((_, timer)) = self.inner.state().timers.remove(id) {
            timer.cancel();
        }
        self.inner.status_event(id, to, "retried by the user");
        self.inner.drive(id);
        Ok(got)
    }

    /// Brings a finished task's branch into the user's current branch (`openchef
    /// merge`, §8.2): a fast-forward when possible, else a merge commit; a conflict is
    /// aborted and reported. The one request that writes the user's working tree.
    ///
    /// # Errors
    ///
    /// `None` for a folder task (D-049): its work is already in place.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the task is done, on a detached HEAD or a tree with
    /// tracked changes, or when git fails.
    pub async fn merge(&self, id: &TaskId) -> Result<(Task, Option<Merged>), Error> {
        let t = self.inner.store.task(id).await?;
        if t.status != TaskStatus::Done {
            return Err(Error::Invalid(format!(
                "task {id} is {}; only done tasks can be merged",
                t.status
            )));
        }
        if t.workspace != Workspace::Git {
            return Ok((t, None));
        }
        let Some(branch) = t.branch.clone() else {
            return Err(Error::Invalid(format!("task {id} has no branch")));
        };
        let repo = Repo::open(&t.repo_root)
            .await
            .map_err(|e| Error::Invalid(e.to_string()))?;
        let merged = repo
            .merge_into_current(&branch)
            .await
            .map_err(|e| Error::Invalid(e.to_string()))?;
        Ok((t, Some(merged)))
    }

    /// Puts a folder task's folder back as it was before the task (`openchef undo`,
    /// D-049): changed files restored, added files removed, excluded files and the
    /// folder's own empty directories untouched. The folder as it was just before is
    /// kept in a commit first, so nothing is lost; [`Undone`] says how to get it back.
    ///
    /// After a task that finished, every change of the task is in its commits, so a
    /// change since then is the user's and undo refuses rather than revert it. After a
    /// cancelled or failed task, uncommitted changes are the agent's unfinished work.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for git or untracked tasks, a task still working, a task
    /// without a shadow, a finished task's folder changed since, or a folder grown past
    /// the size guard (the copy kept first would hash it, #105); git failures.
    pub async fn undo(&self, id: &TaskId) -> Result<Undone, Error> {
        let t = self.inner.store.task(id).await?;
        match t.workspace {
            Workspace::Folder => {}
            Workspace::Git => {
                return Err(Error::Invalid(format!(
                    "task {id} worked on its own branch; your files were not changed"
                )));
            }
            Workspace::Plain => {
                return Err(Error::Invalid(format!(
                    "task {id} worked in a folder too big to track; there is nothing to undo with"
                )));
            }
        }
        if !t.status.is_terminal() {
            return Err(Error::Invalid(format!(
                "task {id} is {}; cancel it before undoing",
                t.status
            )));
        }
        let Some(base) = t.base_commit.clone() else {
            return Err(Error::Invalid(format!("task {id} changed nothing")));
        };
        let cfg = &self.inner.engine.cfg;
        // Opened, never started: a new baseline now would make undo a no-op.
        let wt = match crate::engine::open_shadow(cfg, id, &t.repo_root)? {
            Some(Tracked::Shadow(wt)) => wt,
            Some(Tracked::Untracked { .. }) => {
                return Err(Error::Invalid(format!(
                    "task {id} worked in a folder too big to track; there is nothing to undo with"
                )));
            }
            None => {
                return Err(Error::Invalid(format!(
                    "OpenChef has no record of {} for task {id}",
                    t.repo_root.display()
                )));
            }
        };
        let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
        let changed = wt.changed().await.map_err(git)?;
        if t.status == TaskStatus::Done && !changed.is_empty() {
            return Err(Error::Invalid(format!(
                "{} changed after task {id} finished ({}); undo would lose that",
                t.repo_root.display(),
                changed.join(", ")
            )));
        }
        // The copy kept first must not hash what the size guard keeps out (#105).
        let outgrown = match wt.outgrown(&self.inner.life).await {
            Ok(why) => why,
            Err(openchef_gitws::Error::Cancelled) => return Err(Error::Stopping),
            Err(e) => return Err(git(e)),
        };
        if let Some(why) = outgrown {
            return Err(Error::Invalid(format!(
                "{why}; undo first keeps a copy of the folder, so remove the large files you do not need, then undo again"
            )));
        }
        let saved = wt
            .snapshot(
                &format!("OpenChef: the folder before undoing task {id}"),
                // Not under the older single `refs/openchef/before-undo` ref, which a
                // shadow made before #132 may still hold: git keeps a ref and a
                // directory of refs of the same name apart.
                "refs/openchef/undo",
            )
            .await
            .map_err(git)?;
        wt.restore(&base).await.map_err(git)?;
        let recover = format!(
            "git --git-dir \"{}\" --work-tree \"{}\" checkout {saved} -- .",
            crate::engine::shadow_dir(cfg, id).display(),
            t.repo_root.display()
        );
        Ok(Undone {
            task: t,
            saved,
            recover,
        })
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
        if a.status != openchef_core::AttemptStatus::Running
            || a.role != openchef_core::AttemptRole::Implement
        {
            return Err(Error::Invalid(format!(
                "attempt {attempt} is not a running implementer ({} {})",
                a.role, a.status
            )));
        }
        if let crate::steer::Order::Reassign { agent, .. } = &order {
            let t = self.inner.store.task(task).await?;
            self.inner
                .engine
                .cfg
                .router
                .admit_named(&t, agent)
                .map_err(|why| Error::Invalid(format!("cannot reassign to {agent}: {why}")))?;
        }
        if !self.inner.engine.board.post(attempt, order) {
            return Err(Error::Invalid(format!(
                "attempt {attempt} has finished implementing (its step is in review)"
            )));
        }
        Ok(())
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
        let steps = self.inner.store.steps(task).await?;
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
        self.inner.events.publish(ev);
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

    /// Approves a pipeline's plan: its steps run (§7.5 phase 3).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the task awaits approval.
    pub async fn approve(&self, id: &TaskId) -> Result<Task, Error> {
        self.inner
            .approve(id, "plan approved by the user", true)
            .await
    }

    /// Approves a pipeline's plan for Chef (D-061): with the user's recorded consent or
    /// `[chef] auto_start`. The user did not see the plan's commands in a plan box, so
    /// they keep the planner-command check (#309).
    ///
    /// # Errors
    ///
    /// As [`Service::approve`].
    pub async fn approve_by_chef(&self, id: &TaskId) -> Result<Task, Error> {
        self.inner.approve(id, "plan approved by Chef", false).await
    }

    /// Rejects a pipeline's plan, cancelling the task.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the task awaits approval.
    pub async fn reject(&self, id: &TaskId, reason: Option<&str>) -> Result<Task, Error> {
        let t = self.inner.awaiting(id).await?;
        let why = reason.map_or_else(
            || "plan rejected".to_owned(),
            |r| format!("plan rejected: {r}"),
        );
        let got = self
            .inner
            .store
            .transition_task(
                id,
                t.status,
                TaskStatus::Cancelled,
                TaskChange {
                    reason: Some(why.clone()),
                    ..TaskChange::default()
                },
            )
            .await?;
        let _was_auto = self.inner.state().auto_approve.remove(id);
        self.inner.status_event(id, TaskStatus::Cancelled, &why);
        self.inner.events.close_task(id);
        Ok(got)
    }

    /// Replaces a pipeline's plan before approval (`openchef plan edit`), under the same
    /// validation as the planner's.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an invalid plan or a task that does not await approval.
    pub async fn edit_plan(&self, id: &TaskId, p: &Plan) -> Result<Vec<Step>, Error> {
        self.replan(id, p, "the user").await
    }

    /// [`Service::edit_plan`] for Chef: the event names Chef, so Chef and the user can
    /// tell their edits apart (#312).
    ///
    /// # Errors
    ///
    /// As [`Service::edit_plan`].
    pub async fn edit_plan_by_chef(&self, id: &TaskId, p: &Plan) -> Result<Vec<Step>, Error> {
        self.replan(id, p, "Chef").await
    }

    /// The branch a done task's work is in, when it was merged by anyone (#312), so
    /// Chef does not offer a merge the user made. `None` for a folder task, a task that
    /// is not done, or a branch not merged yet.
    pub async fn merged_into(&self, t: &Task) -> Option<String> {
        let branch = t
            .branch
            .as_deref()
            .filter(|_| t.status == TaskStatus::Done)?;
        merged_into(&t.repo_root, branch).await
    }

    async fn replan(&self, id: &TaskId, p: &Plan, by: &str) -> Result<Vec<Step>, Error> {
        let _t = self.inner.awaiting(id).await?;
        let problems = crate::plan::problems(p);
        if !problems.is_empty() {
            return Err(Error::Invalid(format!(
                "the plan is not valid: {}",
                problems.join("; ")
            )));
        }
        let steps = self
            .inner
            .store
            .set_plan(id, p.steps(id, self.inner.now()))
            .await
            .map_err(|e| {
                if e.is_invalid() {
                    Error::Invalid(e.to_string())
                } else {
                    Error::Store(e)
                }
            })?;
        let mut ev = Event::new(id, self.inner.now(), EventKind::Notice);
        ev.message = Some(format!("plan edited by {by}: {} steps", steps.len()));
        self.inner.events.publish(ev);
        Ok(steps)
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

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> OffsetDateTime {
        self.now
            .as_ref()
            .map_or_else(OffsetDateTime::now_utc, |c| c())
    }

    async fn report(&self, id: &TaskId) -> Result<Report, Error> {
        let task = self.store.task(id).await?;
        let steps = self.store.steps(id).await?;
        let attempts = self.store.attempts(id).await?;
        let approvals = self
            .store
            .approvals(openchef_store::ApprovalFilter {
                task: Some(id.clone()),
                ..openchef_store::ApprovalFilter::default()
            })
            .await?;
        let findings = self.store.findings(id).await?;
        // Reading a long log is file work: off the async workers, keeping only the
        // events the report reads.
        let (log, task_id) = (Arc::clone(&self.events), id.clone());
        let events = tokio::task::spawn_blocking(move || log.history(&task_id, report::wanted))
            .await
            .map_err(|e| Error::EventLog(format!("read the event log: {e}")))?
            .map_err(Error::EventLog)?;
        // Chef works for every task: the moves it made while this one ran.
        let until = task.status.is_terminal().then_some(task.updated_at);
        let chef_moves = self.store.chef_moves(task.created_at, until).await?;
        let mut r = report::assemble(report::Facts {
            task: &task,
            steps: &steps,
            attempts: &attempts,
            approvals: &approvals,
            findings: &findings,
            events: &events,
            chef_moves: &chef_moves,
        });
        if let Some(report::Merge::Branch { branch, .. }) = &r.merge
            && let Some(into) = merged_into(&task.repo_root, branch).await
        {
            r.merge = Some(report::Merge::Merged {
                branch: branch.clone(),
                into,
            });
        }
        Ok(r)
    }

    /// Tells the user an unattended task reached a final state (§21.4): done, failed
    /// or needing attention, which an engine run ends in. Each state is told once.
    async fn tell_final(&self, t: &Task) {
        let Some(notify) = &self.notify else {
            return;
        };
        let final_state = match t.status {
            TaskStatus::Done | TaskStatus::Failed | TaskStatus::NeedsAttention => true,
            // Cancelling is the user's own doing; the others are not final.
            TaskStatus::Cancelled
            | TaskStatus::Planning
            | TaskStatus::AwaitingApproval
            | TaskStatus::Running
            | TaskStatus::Reviewing
            | TaskStatus::WaitingQuota => false,
        };
        if !t.unattended || !final_state {
            return;
        }
        let first = self.state().notified.insert(t.id.clone(), t.updated_at) != Some(t.updated_at);
        if !first {
            return;
        }
        let text = match self.report(&t.id).await {
            Ok(r) => r.notification(),
            // Without the counts the user still learns the task stopped.
            Err(_) => format!(
                "{}: {} (openchef report {})",
                title(&t.prompt),
                t.status.as_str().replace('_', " "),
                t.id
            ),
        };
        notify("OpenChef", &text);
    }

    fn status_event(&self, id: &TaskId, status: TaskStatus, message: &str) {
        let mut ev = Event::new(id, self.now(), EventKind::TaskStatus);
        ev.status = Some(status.to_string());
        ev.message = (!message.is_empty()).then(|| message.to_owned());
        self.sink.publish(ev);
    }

    /// Where a request works (D-049): a git repository, or a folder outside any, which
    /// gets no shadow yet. A folder is refused when another active task works in it or
    /// around it (each would take the other's edits, and undo them), when it holds
    /// OpenChef's own files, and for `--sandbox` when it is a whole home or root folder,
    /// which the sandbox would leave entirely writable.
    async fn locate(
        &self,
        id: &TaskId,
        dir: &Path,
        mode: Mode,
        sandbox: bool,
    ) -> Result<(Located, Option<Admission<'_>>), Error> {
        match Repo::open(dir).await {
            Ok(repo) => return Ok((Located::Git(repo.root), None)),
            Err(openchef_gitws::Error::NotRepository { .. }) => {}
            Err(e) => return Err(Error::Invalid(e.to_string())),
        }
        if mode == Mode::Team {
            return Err(Error::Invalid(
                "team mode needs a git repository: its workers work in separate checkouts".into(),
            ));
        }
        let folder = plain_path(
            std::fs::canonicalize(dir)
                .map_err(|e| Error::Invalid(format!("{}: {e}", dir.display())))?,
        );
        let cfg = &self.engine.cfg;
        // Compared resolved, as the folder is: the home may be spelled through a link
        // (macOS /var -> /private/var) or a Windows 8.3 short name (RUNNER~1).
        let own = cfg.shadow_root.parent().map(|home| {
            std::fs::canonicalize(home).map_or_else(|_| home.to_path_buf(), plain_path)
        });
        if let Some(own) = own
            && (folder.starts_with(&own) || own.starts_with(&folder))
        {
            return Err(Error::Invalid(format!(
                "{} holds OpenChef's own files ({}); choose another folder",
                folder.display(),
                own.display()
            )));
        }
        if sandbox && openchef_gitws::is_root(&folder, cfg.user_home.as_deref()) {
            return Err(Error::Invalid(format!(
                "--sandbox cannot bound {}: a sandbox in a whole home or root folder could \
                 write everywhere in it",
                folder.display()
            )));
        }
        // Claimed before the store is read: a request that claims after another's row
        // is written sees that row, one that claims before it sees the claim.
        let admission = self.admit(id, &folder)?;
        let active = self
            .store
            .tasks(TaskFilter {
                active: true,
                limit: None,
            })
            .await?;
        if let Some(t) = active.iter().find(|t| {
            t.workspace != Workspace::Git
                && (t.repo_root.starts_with(&folder) || folder.starts_with(&t.repo_root))
        }) {
            return Err(folder_busy(&t.id, &t.repo_root));
        }
        Ok((Located::Folder(folder), Some(admission)))
    }

    /// Claims `folder` for request `id`, unless another request being admitted works in
    /// it or around it.
    fn admit(&self, id: &TaskId, folder: &Path) -> Result<Admission<'_>, Error> {
        let mut state = self.state();
        if let Some((other, path)) = state
            .admitting
            .iter()
            .find(|(_, p)| p.starts_with(folder) || folder.starts_with(p))
        {
            return Err(folder_busy(other, path));
        }
        let _replaced = state.admitting.insert(id.clone(), folder.to_path_buf());
        Ok(Admission {
            inner: self,
            id: id.clone(),
        })
    }

    /// The workspace kind of a located request; a folder gets its shadow now, with the
    /// baseline of the folder before anything ran.
    async fn track(&self, id: &TaskId, located: &Located, kind: Kind) -> Result<Workspace, Error> {
        let folder = match located {
            Located::Git(_) => return Ok(Workspace::Git),
            Located::Folder(f) => f,
        };
        let cfg = &self.engine.cfg;
        // A stopping daemon stops the size scan and the baseline (#105).
        let tracked = match crate::engine::shadow(cfg, id, folder, &self.life).await {
            Ok(t) => t,
            Err(crate::engine::Error::Git(e)) => return Err(Error::Invalid(e.to_string())),
            Err(crate::engine::Error::Shutdown) => return Err(Error::Stopping),
            Err(e) => return Err(e.into()),
        };
        match tracked {
            Tracked::Shadow(_) => Ok(Workspace::Folder),
            Tracked::Untracked { reason, .. } if kind == Kind::Pipeline => {
                // Nothing to review or audit without a diff; the shadow is not needed.
                crate::engine::remove_shadow(cfg, id);
                Err(Error::Invalid(format!(
                    "{reason}; only `openchef run` works there (a pipeline reviews diffs)"
                )))
            }
            Tracked::Untracked { .. } => Ok(Workspace::Plain),
        }
    }

    fn permissions(
        &self,
        repo: &Path,
        asked: Option<PermissionMode>,
    ) -> Result<PermissionMode, Error> {
        if let Some(mode) = asked {
            return Ok(mode);
        }
        let Some(default) = &self.default_permissions else {
            return Ok(PermissionMode::Manual);
        };
        match default(repo).map_err(Error::Invalid)? {
            PermissionMode::BypassPermissions => Err(Error::Invalid(
                "bypassPermissions cannot be a default; ask for it per task with --permission-mode"
                    .into(),
            )),
            mode @ (PermissionMode::Manual
            | PermissionMode::AcceptEdits
            | PermissionMode::Plan
            | PermissionMode::Auto
            | PermissionMode::DontAsk) => Ok(mode),
        }
    }

    /// The task, if it awaits approval.
    async fn awaiting(&self, id: &TaskId) -> Result<Task, Error> {
        let t = self.store.task(id).await?;
        if t.status != TaskStatus::AwaitingApproval {
            return Err(Error::Invalid(format!(
                "task {id} is {}; only a plan awaiting approval can be approved, edited or rejected",
                t.status
            )));
        }
        Ok(t)
    }

    async fn approve(
        self: &Arc<Self>,
        id: &TaskId,
        why: &str,
        by_user: bool,
    ) -> Result<Task, Error> {
        let t = self.awaiting(id).await?;
        let change = TaskChange {
            plan_approved_by_user: by_user,
            ..TaskChange::default()
        };
        let got = self
            .store
            .transition_task(id, t.status, TaskStatus::Running, change)
            .await?;
        let _was_auto = self.state().auto_approve.remove(id);
        self.status_event(id, TaskStatus::Running, why);
        self.drive(id);
        Ok(got)
    }

    /// Where a stopped task resumes: planning for a pipeline without a plan yet.
    async fn resume_status(&self, t: &Task) -> Result<TaskStatus, Error> {
        if t.kind == Kind::Pipeline && self.store.steps(&t.id).await?.is_empty() {
            Ok(TaskStatus::Planning)
        } else {
            Ok(TaskStatus::Running)
        }
    }

    /// Starts an engine run for a task unless one is in progress.
    fn drive(self: &Arc<Self>, id: &TaskId) {
        let token = {
            let mut st = self.state();
            if st.stopped || st.running.contains_key(id) {
                return;
            }
            let token = CancellationToken::new();
            drop(st.running.insert(id.clone(), token.clone()));
            token
        };
        let (inner, id) = (Arc::clone(self), id.clone());
        drop(self.tracker.spawn(async move {
            let result = inner.engine.run(&id, &token).await;
            let stopped = {
                let mut st = inner.state();
                drop(st.running.remove(&id));
                st.stopped
            };
            let ok = match result {
                Ok(()) => true,
                Err(crate::engine::Error::Shutdown) if stopped => return, // recovery resumes it
                Err(e) => {
                    let mut ev = Event::new(&id, inner.now(), EventKind::Notice);
                    ev.message = Some(format!("run failed: {e}"));
                    inner.events.publish(ev);
                    false
                }
            };
            let Ok(t) = inner.store.task(&id).await else {
                return;
            };
            if t.status == TaskStatus::WaitingQuota {
                inner.schedule(&id, t.resume_at);
            } else if t.status.is_terminal() {
                inner.tell_final(&t).await;
                inner.events.close_task(&id);
            } else if t.status == TaskStatus::NeedsAttention {
                inner.tell_final(&t).await;
            } else if t.status == TaskStatus::AwaitingApproval
                && inner.state().auto_approve.remove(&id)
            {
                if let Err(e) = inner.approve(&id, "approved by --yes", false).await {
                    let mut ev = Event::new(&id, inner.now(), EventKind::Notice);
                    ev.message = Some(format!("automatic approval failed: {e}"));
                    inner.events.publish(ev);
                }
            } else if t.status.is_active() && ok && !stopped {
                // A retry or approval landed while this run was still cleaning up: its
                // drive was a no-op, so run again. A pipeline without a plan is retried
                // to planning, not running (#269). A failed run is not restarted here,
                // or a persistent error would spin; the next start recovers it.
                inner.drive(&id);
            }
        }));
    }

    /// Wakes a `waiting_quota` task at its resume time.
    fn schedule(self: &Arc<Self>, id: &TaskId, at: Option<OffsetDateTime>) {
        let wait = at.map_or(Duration::ZERO, |at| {
            Duration::try_from(at - self.now()).unwrap_or(Duration::ZERO)
        });
        let (generation, cancel) = {
            let mut st = self.state();
            if st.stopped {
                return;
            }
            st.next_timer += 1;
            let generation = st.next_timer;
            let cancel = CancellationToken::new();
            if let Some((_, old)) = st.timers.insert(id.clone(), (generation, cancel.clone())) {
                old.cancel();
            }
            (generation, cancel)
        };
        let (inner, id) = (Arc::clone(self), id.clone());
        drop(self.tracker.spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            {
                let mut st = inner.state();
                if st.stopped || st.timers.get(&id).is_none_or(|(g, _)| *g != generation) {
                    return; // replaced, cancelled or shutting down
                }
                drop(st.timers.remove(&id));
            }
            let to = match inner.store.task(&id).await {
                Ok(t) => match inner.resume_status(&t).await {
                    Ok(to) => to,
                    Err(_) => TaskStatus::Running,
                },
                Err(_) => TaskStatus::Running,
            };
            match inner
                .store
                .transition_task(&id, TaskStatus::WaitingQuota, to, TaskChange::default())
                .await
            {
                Ok(_) => {
                    inner.status_event(&id, to, "quota reset; resuming");
                    inner.drive(&id);
                }
                Err(e) if e.is_conflict() => {}
                Err(e) => {
                    let mut ev = Event::new(&id, inner.now(), EventKind::Notice);
                    ev.message = Some(format!("wake after quota reset failed: {e}"));
                    inner.events.publish(ev);
                }
            }
        }));
    }
}

/// How many processes of a previous daemon were killed. A failure does not stop
/// recovery, but it is reported (#206): such a process may still be writing into a
/// worktree that a resumed task now works in too.
fn leftovers_killed(result: Result<usize, crate::engine::Error>, on_fail: &OnFail) -> usize {
    result.unwrap_or_else(|e| {
        on_fail(format!(
            "a process left by a previous daemon may still be running: {e}"
        ));
        0
    })
}

/// The branch `branch` was merged into (#288), asking git, so a merge by Chef, by
/// `openchef merge` or by hand all count. `None` when it is not merged or the repository
/// cannot be read: the report then shows how to merge.
async fn merged_into(repo_root: &Path, branch: &str) -> Option<String> {
    let repo = Repo::open(repo_root).await.ok()?;
    if !repo.contains(branch).await.ok()? {
        return None;
    }
    Some(
        repo.current_branch()
            .await
            .unwrap_or_else(|| "HEAD".to_owned()),
    )
}

/// `v` without surrounding blanks; `None` when nothing is left.
fn trimmed(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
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
