//! Configuration, errors and the life of one `run` call.
//!
//! Every state change goes through the store before the side effect it authorizes
//! (write-ahead rule, §11). A store conflict on the task means someone else (a CLI
//! cancel) moved it out of the active states; the engine then stops without touching
//! it. A shutdown stops the engine without changing any state, so recovery can resume
//! exactly where it stopped (§5.3).

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use openchef_core::{Step, Task, TaskId, TaskStatus, Workspace};
use openchef_gitws::{Repo, Tracked, Worktree};
use openchef_runtime::{BoxFuture, SessionSpec};
use openchef_store::{Store, TaskChange};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::events::{Discard, Event, EventKind, Sink};
use crate::router::{Agent, Router};
use crate::runtimes::Runtimes;

/// Bounds the work on one step (§7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// How many times a step's failure (verification, loop, stall) is fed back to the
    /// agent before the task needs attention.
    pub max_retries: u32,
    /// Bounds one turn.
    pub turn_timeout: Duration,
    /// Bounds the time without any event in a turn.
    pub idle_timeout: Duration,
    /// Identical consecutive tool calls that count as a loop.
    pub loop_repeats: u32,
    /// Backoffs on `rate_limited` per attempt.
    pub rate_limit_retries: u32,
    /// Caps one rate-limit wait.
    pub max_backoff: Duration,
    /// Bounds one verification run.
    pub verify_timeout: Duration,
    /// Bounds waiting for a turn to end after an interrupt.
    pub stop_wait: Duration,
    /// Steps a `team` task works on at once (§8.1, D-041).
    pub team_workers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_retries: 2,
            turn_timeout: Duration::from_mins(30),
            idle_timeout: Duration::from_mins(10),
            loop_repeats: 5,
            rate_limit_retries: 3,
            max_backoff: Duration::from_mins(5),
            verify_timeout: Duration::from_mins(10),
            stop_wait: Duration::from_secs(30),
            team_workers: 3,
        }
    }
}

/// Returns the session settings for an agent working on a task in a role: permission
/// mode and rules, env, approver, `ask_user`. Every role but `implement` reads only and
/// gets `plan` mode (§7.5). The engine sets dir, model, effort, log path and `on_spawn`
/// itself. A deferred turn's session also gets the request the user approved (R7.2):
/// the approver allows exactly that request without asking, and decides every other
/// one as usual. It comes as the queued [`openchef_store::Resume`], which keeps the
/// request as recorded, input included (#130). An implementer of a plan the user
/// approved on screen also gets its step's verification command (#398): the user saw it
/// in the plan box, so the agent may run exactly that without asking.
pub type SpecFor = Arc<
    dyn Fn(
            &Task,
            &Agent,
            openchef_core::AttemptRole,
            Option<&openchef_store::Resume>,
            Option<&str>,
        ) -> Result<SessionSpec, String>
        + Send
        + Sync,
>;

/// A sandboxed task's verification sandbox and the environment it adds.
pub type ConfineVerify = Arc<
    dyn Fn(&Task) -> Result<(openchef_procs::Confine, Vec<(OsString, OsString)>), String>
        + Send
        + Sync,
>;

/// The process that must end before `agent`'s next session of a task can start in the
/// sandbox, or `None` when nothing is to be prepared (#717).
pub type PrepareSandbox =
    Arc<dyn Fn(&Task, &Agent) -> Result<Option<openchef_procs::Spec>, String> + Send + Sync>;

/// Decides whether a verification command the planner wrote may run in `task`'s
/// workspace (#206), with the checks an agent's shell command gets: `Err` says why not,
/// and the command does not run. It may wait for Chef to decide a critical one (D-094);
/// the token stops the wait.
pub type CheckVerify = Arc<
    dyn Fn(&Task, &str, &CancellationToken) -> BoxFuture<'static, Result<(), String>> + Send + Sync,
>;

/// What earlier tasks taught about the project of a task, for its planner; empty when
/// nothing is known (#334).
pub type Lessons = Arc<dyn Fn(&Task) -> BoxFuture<'static, String> + Send + Sync>;

/// Learns that a pool ran out of quota until a time (`None`: unknown), so routing can
/// cool it down (§10.3).
pub type PoolExhausted = Arc<dyn Fn(&str, Option<OffsetDateTime>) + Send + Sync>;
/// Waits; tests replace it.
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;
/// The clock.
pub type Clock = Arc<dyn Fn() -> OffsetDateTime + Send + Sync>;

/// Wires the engine to the rest of the daemon.
#[derive(Clone)]
pub struct Config {
    /// The state database.
    pub store: Store,
    /// The runtimes by name.
    pub runtimes: Runtimes,
    /// Agent selection.
    pub router: Arc<dyn Router>,
    /// Session settings per agent and task.
    pub spec_for: SpecFor,
    /// Prepares the sandbox before a session starts, so that the CLI's start limit
    /// measures only the CLI; `None` prepares nothing.
    pub prepare_sandbox: Option<PrepareSandbox>,
    /// The environment of verification commands (see [`crate::verify::minimal_env`]).
    pub verify_env: Vec<(OsString, OsString)>,
    /// The sandbox for a sandboxed task's verification commands, with the variables
    /// it adds (private `TMPDIR`, redirected caches); `None` runs them unconfined.
    pub confine_verify: Option<ConfineVerify>,
    /// Checks a pipeline's verification commands, which the planner wrote, before each
    /// run; `None` runs them unchecked.
    pub check_verify: Option<CheckVerify>,
    /// Lessons for the planner; `None` tells it nothing.
    pub lessons: Option<Lessons>,
    /// `~/.openchef/worktrees`.
    pub worktree_root: PathBuf,
    /// `~/.openchef/shadow`: private git directories of folder tasks (D-049).
    pub shadow_root: PathBuf,
    /// The user's home directory, never tracked whole (D-049).
    pub user_home: Option<PathBuf>,
    /// `~/.openchef/sessions`.
    pub session_root: PathBuf,
    /// `[retention] days = 0`: nothing a finished task left is removed.
    pub keep_finished: bool,
    /// Limits.
    pub limits: Limits,
    /// Debate depth and budget (§7.5, D-040).
    pub debate: openchef_core::Debate,
    /// Quota cooldown feedback.
    pub pool_exhausted: Option<PoolExhausted>,
    /// Live events.
    pub sink: Arc<dyn Sink>,
    /// Waits (default: a Tokio timer).
    pub sleep: Option<Sleep>,
    /// The clock (default: the system time).
    pub now: Option<Clock>,
}

impl Config {
    /// A configuration with default limits, no live events and the system clock.
    #[must_use]
    pub fn new(
        store: Store,
        runtimes: Runtimes,
        router: Arc<dyn Router>,
        spec_for: SpecFor,
        home: &std::path::Path,
    ) -> Self {
        Self {
            store,
            runtimes,
            router,
            spec_for,
            prepare_sandbox: None,
            verify_env: Vec::new(),
            confine_verify: None,
            check_verify: None,
            lessons: None,
            worktree_root: home.join("worktrees"),
            shadow_root: home.join("shadow"),
            user_home: std::env::home_dir(),
            session_root: home.join("sessions"),
            keep_finished: false,
            limits: Limits::default(),
            debate: openchef_core::Debate::default(),
            pool_exhausted: None,
            sink: Arc::new(Discard),
            sleep: None,
            now: None,
        }
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("runtimes", &self.runtimes.keys().collect::<Vec<_>>())
            .field("worktree_root", &self.worktree_root)
            .field("session_root", &self.session_root)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

/// Why the engine stopped without finishing.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The task is not (or no longer) running: run on a parked or finished task, or a
    /// cancel moved it under the engine.
    #[error("engine: task {task} is {status}")]
    NotActive {
        /// The task.
        task: TaskId,
        /// Its status.
        status: TaskStatus,
    },
    /// The daemon is shutting down; the task stays as it is for recovery.
    #[error("engine: shutting down")]
    Shutdown,
    /// The configuration cannot drive tasks.
    #[error("engine: {0}")]
    Config(String),
    /// A store operation failed.
    #[error("engine: {0}")]
    Store(#[from] openchef_store::Error),
    /// A git operation failed.
    #[error("engine: {0}")]
    Git(#[from] openchef_gitws::Error),
    /// Verification could not run.
    #[error("engine: {0}")]
    Verify(#[from] crate::verify::Error),
    /// A verification command was refused before it ran.
    #[error("engine: {0}")]
    VerifyRefused(String),
    /// A session could not be used.
    #[error("engine: {0}")]
    Session(String),
}

impl Error {
    /// Whether the task is no longer the engine's to drive.
    pub(crate) fn stopped(&self) -> bool {
        matches!(
            self,
            Self::NotActive { .. }
                | Self::Store(openchef_store::Error::Conflict { entity: "task", .. })
        )
    }
}

/// Drives tasks. It holds no per-task state, so one engine serves every task.
#[derive(Debug, Clone)]
pub struct Engine {
    pub(crate) cfg: Arc<Config>,
    /// Chef's orders to running attempts (D-046).
    pub(crate) board: Arc<crate::steer::Board>,
}

impl Engine {
    /// Checks `cfg`.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when it cannot drive tasks.
    pub fn new(cfg: Config) -> Result<Self, Error> {
        if cfg.runtimes.is_empty() {
            return Err(Error::Config("no runtimes are configured".into()));
        }
        if !cfg.worktree_root.is_absolute() || !cfg.session_root.is_absolute() {
            return Err(Error::Config(
                "worktree and session roots must be absolute".into(),
            ));
        }
        Ok(Self {
            cfg: Arc::new(cfg),
            board: Arc::default(),
        })
    }

    pub(crate) fn now(&self) -> OffsetDateTime {
        self.cfg
            .now
            .as_ref()
            .map_or_else(OffsetDateTime::now_utc, |c| c())
    }

    /// Waits `d` unless `shutdown` fires first.
    pub(crate) async fn sleep(
        &self,
        d: Duration,
        shutdown: &CancellationToken,
    ) -> Result<(), Error> {
        let wait: BoxFuture<'static, ()> = match &self.cfg.sleep {
            Some(s) => s(d),
            None => Box::pin(tokio::time::sleep(d)),
        };
        tokio::select! {
            () = wait => Ok(()),
            () = shutdown.cancelled() => Err(Error::Shutdown),
        }
    }

    /// Drives a task until it leaves the active states. `Ok` when it reached done,
    /// `waiting_quota` or `needs_attention`, or someone else moved it; [`Error::Shutdown`]
    /// when `shutdown` fired, leaving it for recovery; other errors after parking the
    /// task in `needs_attention` (or when even that failed). A task with a deferred turn
    /// queued (R7.2) runs that turn instead of its steps.
    ///
    /// # Errors
    ///
    /// See above.
    pub async fn run(&self, id: &TaskId, shutdown: &CancellationToken) -> Result<(), Error> {
        let mut r = Run::load(self, id, shutdown).await?;
        let driven = match self.cfg.store.queued_resume(id).await? {
            Some(resume) => r.deferred(resume).await,
            None => r.drive().await,
        };
        let err = match driven {
            Ok(()) => return Ok(()),
            Err(e) if e.stopped() => return Ok(()),
            Err(e) => e,
        };
        // A cancel moves the task out of the active states, which makes the engine's next
        // write conflict on a turn, attempt or step. Either way the task is no longer ours.
        if self
            .cfg
            .store
            .task(id)
            .await
            .is_ok_and(|t| !t.status.is_active())
        {
            return Ok(());
        }
        if matches!(err, Error::Shutdown) || shutdown.is_cancelled() {
            return Err(Error::Shutdown);
        }
        // Something unexpected (store, git, verification): park the task so a human sees
        // it, and report the error.
        match r
            .park(TaskStatus::NeedsAttention, &err.to_string(), None)
            .await
        {
            Ok(()) => Err(err),
            Err(e) if e.stopped() => Err(err),
            Err(e) => Err(Error::Session(format!(
                "{err}; parking it also failed: {e}"
            ))),
        }
    }
}

/// The state of one `run` call.
pub(crate) struct Run<'e> {
    pub(crate) e: &'e Engine,
    pub(crate) shutdown: &'e CancellationToken,
    pub(crate) task: Task,
    pub(crate) steps: Vec<Step>,
    pub(crate) wt: Option<Worktree>,
    /// The step count the debate budget is sized by: the plan's during the council.
    pub(crate) debate_steps: usize,
    /// The "budget used up" notice was published in this run.
    pub(crate) budget_noted: std::sync::atomic::AtomicBool,
    /// Set when this run is a `team` worker on one step (D-041).
    pub(crate) worker: Option<Worker>,
    /// The request the user approved, during a deferred turn (R7.2): its sessions may
    /// run exactly that without asking.
    pub(crate) grant: Option<openchef_store::Resume>,
}

/// Why a run stopped short of finishing: the task's next state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stop {
    pub(crate) status: TaskStatus,
    pub(crate) reason: String,
    pub(crate) resume_at: Option<OffsetDateTime>,
}

/// What makes a run a `team` worker: its own worktree (in `task.worktree`), the commit
/// it started from, and a stop it reports instead of parking the task.
#[derive(Debug, Default)]
pub(crate) struct Worker {
    /// The integration tip the worker started from; a failover resets to it.
    pub(crate) base: String,
    /// The first turn's kind and message, when the step comes back from the queue.
    pub(crate) first: Option<(openchef_core::TurnKind, String)>,
    /// Set by [`Run::park`] instead of moving the task.
    pub(crate) stop: Option<Stop>,
}

impl<'e> Run<'e> {
    async fn load(
        e: &'e Engine,
        id: &TaskId,
        shutdown: &'e CancellationToken,
    ) -> Result<Self, Error> {
        let task = e.cfg.store.task(id).await?;
        if !task.status.is_active() {
            return Err(Error::NotActive {
                task: id.clone(),
                status: task.status,
            });
        }
        let steps = e.cfg.store.steps(id).await?;
        Ok(Self {
            e,
            shutdown,
            task,
            debate_steps: steps.len(),
            steps,
            wt: None,
            budget_noted: std::sync::atomic::AtomicBool::new(false),
            worker: None,
            grant: None,
        })
    }

    /// A worker run on one step of a `team` task: `task` carries the worker's worktree
    /// and branch, `wt` is that worktree.
    pub(crate) fn worker(
        e: &'e Engine,
        shutdown: &'e CancellationToken,
        task: Task,
        steps: Vec<Step>,
        wt: Worktree,
        worker: Worker,
    ) -> Self {
        Self {
            e,
            shutdown,
            task,
            debate_steps: steps.len(),
            steps,
            wt: Some(wt),
            budget_noted: std::sync::atomic::AtomicBool::new(false),
            worker: Some(worker),
            grant: None,
        }
    }

    pub(crate) fn store(&self) -> &Store {
        &self.e.cfg.store
    }

    pub(crate) fn event(&self, kind: EventKind) -> Event {
        Event::new(&self.task.id, self.e.now(), kind)
    }

    pub(crate) fn publish(&self, event: Event) {
        self.e.cfg.sink.publish(event);
    }

    pub(crate) fn notice(&self, step: u32, attempt: Option<i64>, message: impl Into<String>) {
        let mut ev = self.event(EventKind::Notice);
        ev.step = Some(step);
        ev.attempt = attempt;
        ev.message = Some(message.into());
        self.publish(ev);
    }

    pub(crate) fn worktree(&self) -> Result<&Worktree, Error> {
        self.wt
            .as_ref()
            .ok_or_else(|| Error::Config("the workspace is not prepared".into()))
    }

    pub(crate) fn base_commit(&self) -> &str {
        self.task.base_commit.as_deref().unwrap_or("")
    }

    async fn drive(&mut self) -> Result<(), Error> {
        if self.task.status == TaskStatus::Planning {
            self.workspace().await?;
            if !self.plan().await? {
                return Ok(());
            }
        }
        if !matches!(
            self.task.status,
            TaskStatus::Running | TaskStatus::Reviewing
        ) {
            return Err(Error::Config(format!(
                "task {} is {}; only running or reviewing tasks are driven",
                self.task.id, self.task.status
            )));
        }
        self.workspace().await?;
        self.put_back().await?;
        self.end_verified_attempts().await?;
        // The audit appends its fix step and moves the task back to running in two
        // writes: a daemon stopped between them resumes with the fix step (#206).
        if self.task.status == TaskStatus::Reviewing
            && self.store().audit(&self.task.id).await? == Some(openchef_core::Audit::Fixing)
        {
            self.set_status(TaskStatus::Running, "fixing the audit's findings", None)
                .await?;
        }
        loop {
            // A task stopped while reviewing resumes at its audit.
            if self.task.status == TaskStatus::Running && !self.run_steps().await? {
                return Ok(());
            }
            match self.after_steps().await? {
                crate::auditing::AfterSteps::Done => {
                    let nothing = changed_nothing(&self.e.cfg, &self.task).await;
                    let note = if nothing { CHANGED_NOTHING } else { "" };
                    return self.set_status(TaskStatus::Done, note, None).await;
                }
                crate::auditing::AfterSteps::Fix => {}
                crate::auditing::AfterSteps::Parked => return Ok(()),
            }
        }
    }

    /// Ends the attempts a daemon left running when it stopped between a step becoming
    /// verified and its attempt succeeding: no step picks them up again, and a task with
    /// a running attempt cannot be done.
    async fn end_verified_attempts(&self) -> Result<(), Error> {
        for a in self.store().attempts(&self.task.id).await? {
            let verified = self.steps.iter().any(|s| {
                s.index == a.step_index && s.status == openchef_core::StepStatus::Verified
            });
            if verified
                && a.role == openchef_core::AttemptRole::Implement
                && a.status == openchef_core::AttemptStatus::Running
            {
                drop(self.settle(&a).await?);
                self.store()
                    .end_attempt(a.id, openchef_core::AttemptStatus::Succeeded, "verified")
                    .await?;
            }
        }
        Ok(())
    }

    /// Works on every step not verified yet: in order, or side by side in `team` mode.
    /// `false` when the task was parked.
    async fn run_steps(&mut self) -> Result<bool, Error> {
        if self.task.mode == openchef_core::Mode::Team {
            return self.drive_team().await;
        }
        for i in 0..self.steps.len() {
            if self.steps[i].status == openchef_core::StepStatus::Verified {
                continue;
            }
            if !self.run_step(i).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Creates (or, after a crash, finds) the task's worktree. The paths are recorded
    /// before the worktree exists, so a crash in between leaves something to clean.
    pub(crate) async fn workspace(&mut self) -> Result<(), Error> {
        if self.task.workspace != Workspace::Git {
            return self.folder_workspace().await;
        }
        let repo = Repo::open(&self.task.repo_root).await?;
        if self.task.worktree.is_none() {
            let onto = match self.task.base_branch.clone() {
                Some(b) => Some(b),
                None => repo.current_branch().await,
            };
            let base = match &onto {
                Some(b) => repo.branch_head(b).await.ok_or_else(|| {
                    Error::Config(format!("the repository has no branch {b} any more"))
                })?,
                None => repo.head().await?,
            };
            let branch = format!("openchef/{}", self.task.id);
            let path = self
                .e
                .cfg
                .worktree_root
                .join(repo.id())
                .join(self.task.id.as_str());
            self.store()
                .set_workspace(&self.task.id, &branch, &path, &base, onto.as_deref())
                .await?;
            self.task.base_branch = onto;
            self.task.branch = Some(branch);
            self.task.worktree = Some(path);
            self.task.base_commit = Some(base);
        }
        let (Some(path), Some(branch)) = (&self.task.worktree, &self.task.branch) else {
            return Err(Error::Config(
                "the task's workspace is half recorded".into(),
            ));
        };
        self.wt = Some(
            repo.create_worktree(path, branch, self.base_commit())
                .await?,
        );
        Ok(())
    }

    /// A folder task works in the folder itself, tracked by its shadow (D-049); an
    /// untracked shadow's commits and diffs are empty, so the rest of the engine is the
    /// same for every kind.
    async fn folder_workspace(&mut self) -> Result<(), Error> {
        let wt = match shadow(
            &self.e.cfg,
            &self.task.id,
            &self.task.repo_root,
            self.shutdown,
        )
        .await?
        {
            Tracked::Shadow(wt) | Tracked::Untracked { wt, .. } => wt,
        };
        if self.task.worktree.is_none() {
            let base = wt.root_commit().await?;
            self.store()
                .set_workspace(&self.task.id, &wt.branch, &wt.path, &base, None)
                .await?;
            self.task.branch = Some(wt.branch.clone());
            self.task.worktree = Some(wt.path.clone());
            self.task.base_commit = Some(base);
        }
        self.wt = Some(wt);
        Ok(())
    }

    /// The commit the workspace returns to when work on step `i` is discarded.
    pub(crate) fn last_verified(&self, i: usize) -> String {
        if let Some(w) = &self.worker {
            return w.base.clone();
        }
        self.steps[..i]
            .iter()
            .rev()
            .find_map(|s| s.verified_commit.clone())
            .unwrap_or_else(|| self.base_commit().to_owned())
    }

    /// Re-reads the task right before a side effect the store cannot guard (a git
    /// commit or reset).
    pub(crate) async fn ensure_active(&self) -> Result<(), Error> {
        let t = self.store().task(&self.task.id).await?;
        if t.status.is_active() {
            Ok(())
        } else {
            Err(Error::NotActive {
                task: t.id,
                status: t.status,
            })
        }
    }

    pub(crate) async fn set_status(
        &mut self,
        to: TaskStatus,
        reason: &str,
        resume_at: Option<OffsetDateTime>,
    ) -> Result<(), Error> {
        let change = TaskChange {
            reason: (!reason.is_empty()).then(|| reason.to_owned()),
            resume_at,
            ..TaskChange::default()
        };
        self.task = self
            .store()
            .transition_task(&self.task.id, self.task.status, to, change)
            .await?;
        let mut ev = self.event(EventKind::TaskStatus);
        ev.status = Some(to.to_string());
        ev.message = (!reason.is_empty()).then(|| reason.to_owned());
        self.publish(ev);
        Ok(())
    }

    /// Moves the task to a waiting state; the run ends. A worker only records the stop:
    /// its coordinator parks the task when nothing else can run (D-041).
    pub(crate) async fn park(
        &mut self,
        to: TaskStatus,
        reason: &str,
        resume_at: Option<OffsetDateTime>,
    ) -> Result<(), Error> {
        if let Some(w) = &mut self.worker {
            w.stop = Some(Stop {
                status: to,
                reason: reason.to_owned(),
                resume_at,
            });
            return Ok(());
        }
        self.set_status(to, reason, resume_at).await
    }
}

/// Opens (or starts) the shadow tracking a folder task's folder (D-049). Idempotent, so
/// admission and the engine (also after a restart) share it. `cancel` stops a start's
/// size scan and baseline (#105).
///
/// # Errors
///
/// [`Error::Shutdown`] when cancelled; when git or the file system fails.
pub(crate) async fn shadow(
    cfg: &Config,
    task: &TaskId,
    folder: &std::path::Path,
    cancel: &CancellationToken,
) -> Result<Tracked, Error> {
    openchef_gitws::track_folder(
        folder,
        &shadow_dir(cfg, task),
        &format!("openchef/{task}"),
        cfg.user_home.as_deref(),
        openchef_gitws::Inside::Refuse,
        cancel,
    )
    .await
    .map_err(|e| {
        if matches!(e, openchef_gitws::Error::Cancelled) {
            Error::Shutdown
        } else {
            Error::Git(e)
        }
    })
}

/// The shadow of a folder task if it was started, without starting one (D-049).
///
/// # Errors
///
/// When its state cannot be read.
pub(crate) fn open_shadow(
    cfg: &Config,
    task: &TaskId,
    folder: &std::path::Path,
) -> Result<Option<Tracked>, Error> {
    Ok(openchef_gitws::open_folder(
        folder,
        &shadow_dir(cfg, task),
        &format!("openchef/{task}"),
    )?)
}

/// What a done task that changed no file says beside its status (#679).
pub(crate) const CHANGED_NOTHING: &str = "changed no file";

/// Whether an attempt with this outcome ended a step that made none of the changes its
/// plan expects.
#[must_use]
pub fn left_unchanged(outcome: &str) -> bool {
    outcome.ends_with(CHANGED_NOTHING)
}

/// Whether a task surely changed no file: a step commit is made even for a step
/// that only looked, so there is nothing to merge or undo. `false` when unsure.
pub(crate) async fn changed_nothing(cfg: &Config, t: &Task) -> bool {
    let Some(base) = t.base_commit.as_deref() else {
        return false;
    };
    match (t.workspace, t.branch.as_deref()) {
        (Workspace::Git, Some(branch)) => match Repo::open(&t.repo_root).await {
            Ok(repo) => repo
                .changed_files(base, branch)
                .await
                .is_ok_and(|f| f.is_empty()),
            Err(_) => false,
        },
        (Workspace::Folder, _) => match open_shadow(cfg, &t.id, &t.repo_root) {
            Ok(Some(Tracked::Shadow(wt))) => {
                wt.changed_since(base).await.is_ok_and(|changed| !changed)
            }
            Ok(Some(Tracked::Untracked { .. }) | None) | Err(_) => false,
        },
        (Workspace::Git | Workspace::Plain, _) => false,
    }
}

/// Where a folder task's shadow git directory lives.
pub(crate) fn shadow_dir(cfg: &Config, task: &TaskId) -> PathBuf {
    cfg.shadow_root.join(format!("{task}.git"))
}

/// Removes a folder task's shadow (a task that was never admitted); what is not there
/// is fine.
pub(crate) fn remove_shadow(cfg: &Config, task: &TaskId) {
    let git_dir = shadow_dir(cfg, task);
    let mut control = git_dir.clone().into_os_string();
    control.push(".control");
    for dir in [git_dir, PathBuf::from(control)] {
        // Best effort: a leftover only costs disk space, never a wrong result.
        drop(std::fs::remove_dir_all(dir));
    }
}
