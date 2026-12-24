//! Task methods, notifications and wire types (§12.3), ported from Go `api/tasks.go`.

use openchef_core::{Attempt, Step, Task};
use openchef_engine::Event;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{Client, Error};

/// Starts a task in a test daemon (D-080): users start work by telling Chef, and the
/// real daemon does not serve this method. End-to-end tests and helpers register it.
pub const METHOD_TEST_START: &str = "test/start";
/// Lists tasks.
pub const METHOD_TASK_LIST: &str = "task/list";
/// One task's detail.
pub const METHOD_TASK_GET: &str = "task/get";
/// Cancels a task.
pub const METHOD_TASK_CANCEL: &str = "task/cancel";
/// Restarts a task that needs attention.
pub const METHOD_TASK_RETRY: &str = "task/retry";
/// Brings a done task's branch into the user's branch.
pub const METHOD_TASK_MERGE: &str = "task/merge";
/// Puts a finished folder task's folder back as it was before the task (D-049).
pub const METHOD_TASK_UNDO: &str = "task/undo";
/// Returns a task's past events, then streams new ones as [`NOTIFY_EVENT`] until
/// [`METHOD_TASK_UNWATCH`] or the connection closes.
pub const METHOD_TASK_WATCH: &str = "task/watch";
/// Ends a watch.
pub const METHOD_TASK_UNWATCH: &str = "task/unwatch";
/// Carries one engine event.
pub const NOTIFY_EVENT: &str = "event/appended";
/// Carries [`WatchEnded`] when the daemon ends a watch.
pub const NOTIFY_WATCH_ENDED: &str = "watch/ended";

/// A request the daemon refuses (bad prompt, not a repository, cancelling a finished
/// task); its message is meant for the user as is.
pub const CODE_TASK_INVALID: i64 = -32010;

/// `test/start` ([`METHOD_TEST_START`]): what `task/run` and `task/pipeline` took before
/// D-080.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent wire flags, each absent when false"
)]
pub struct StartParams {
    /// What to do.
    pub prompt: String,
    /// The caller's working directory, absolute; the task runs on its repository.
    pub dir: String,
    /// The verification command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// Pins an agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Overrides the repository's default permission mode for this task.
    #[serde(
        rename = "permissionMode",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub permission_mode: Option<String>,
    /// Runs inside OpenChef's OS sandbox (§21.3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sandbox: bool,
    /// The task's importance floor (`low`, `normal`, `high`, `critical`; §7.4); none is
    /// `normal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub importance: Option<String>,
    /// The workspace mode (`isolated`, `team`; §8.1); none is `isolated`. `team` needs a
    /// pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// After plan approval nothing waits for a person (D-044): routine requests are
    /// allowed, critical ones deferred, questions answered "away".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattended: bool,
    /// A pipeline (plan first); a single-step run otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pipeline: bool,
    /// A pipeline's valid plan runs without waiting for approval.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub yes: bool,
}

/// `task/merge`'s result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeResult {
    /// The task.
    pub task: TaskWire,
    /// `fast_forward`, `merge`, `conflict`, `nothing` for a task that changed no file,
    /// or `in_place` for a folder task (D-049),
    /// whose work is already in the folder.
    pub outcome: String,
    /// The branch it went into: the one the task began on (D-110).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
    /// The user's branch's new commit (not on a conflict).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The conflicting files; the merge was aborted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// The project's commit and merge hooks, which the task's commits did not run
    /// (#575).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks_skipped: Vec<String>,
}

/// `task/undo`'s result (D-049).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoResult {
    /// The task.
    pub task: TaskWire,
    /// The commit that keeps the folder as it was just before the undo.
    pub saved: String,
    /// A command that brings that state back.
    pub recover: String,
}

/// Names a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskParams {
    /// The task id.
    pub id: String,
}

/// `task/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListParams {
    /// Only tasks that are not finished.
    #[serde(default)]
    pub active: bool,
    /// At most this many.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `task/watch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchParams {
    /// The task id.
    pub id: String,
    /// Include the task's past events.
    #[serde(default)]
    pub replay: bool,
}

/// The replayed events; live ones follow as notifications.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchResult {
    /// Past events, oldest first.
    pub events: Vec<Event>,
    /// The task's status in the store when the watch began.
    pub status: String,
    /// That status produces no further events by itself.
    pub finished: bool,
    /// Early events left out of a long replay.
    #[serde(default)]
    pub omitted: usize,
}

/// Tells a client its watch was ended by the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchEnded {
    /// The task id.
    pub id: String,
    /// Why.
    pub reason: String,
}

fn opt_time(t: Option<OffsetDateTime>) -> Option<String> {
    t.and_then(|t| {
        t.format(&time::format_description::well_known::Rfc3339)
            .ok()
    })
}

fn time_text(t: OffsetDateTime) -> String {
    opt_time(Some(t)).unwrap_or_default()
}

fn isolated() -> String {
    openchef_core::Mode::Isolated.to_string()
}

fn normal() -> String {
    openchef_core::Importance::Normal.to_string()
}

/// The wire form of a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWire {
    /// The id.
    pub id: String,
    /// `run` or `pipeline`.
    pub kind: String,
    /// `isolated` or `team`; older daemons send none.
    #[serde(default = "isolated")]
    pub mode: String,
    /// The importance floor; older daemons send none.
    #[serde(default = "normal")]
    pub importance: String,
    /// Its status.
    pub status: String,
    /// The request.
    pub prompt: String,
    /// The repository.
    pub repo: String,
    /// Its branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Its worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The commit the branch started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    /// The pinned agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Why it needs attention, failed or was cancelled, or what a done task left open
    /// (D-137).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Its permission mode (§9.1).
    pub permission_mode: String,
    /// When a `waiting_quota` task resumes (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_at: Option<String>,
    /// Created (RFC 3339).
    pub created_at: String,
    /// Last changed (RFC 3339).
    pub updated_at: String,
    /// Runs without waiting for a person (D-044).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattended: bool,
    /// Runs inside OpenChef's OS sandbox (§21.3): the user may decide a request Chef
    /// is still deciding (D-068).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sandbox: bool,
    /// `git`, `folder` or `plain` (D-049).
    #[serde(default = "git_workspace")]
    pub workspace: String,
    /// The conversation Chef started it from (#446); older daemons send none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<i64>,
    /// Done lately, and its change is in no branch of the user's yet. Only `task/list`
    /// fills it, from a look at git that is a few seconds old.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmerged: bool,
}

impl TaskWire {
    /// What a done task left open, without the why (D-137): `goal not reached` or
    /// `changed no file`.
    #[must_use]
    pub fn done_note(&self) -> Option<&str> {
        let reason = self.reason.as_deref().filter(|_| self.status == "done")?;
        Some(reason.split_once(':').map_or(reason, |(note, _)| note))
    }

    /// Whether Chef judged that this done task did not reach its goal (D-137).
    #[must_use]
    pub fn missed(&self) -> bool {
        self.done_note() == Some(openchef_engine::service::GOAL_MISSED)
    }
}

fn git_workspace() -> String {
    "git".to_owned()
}

impl From<&Task> for TaskWire {
    fn from(t: &Task) -> Self {
        Self {
            id: t.id.to_string(),
            kind: t.kind.to_string(),
            mode: t.mode.to_string(),
            importance: t.importance.to_string(),
            status: t.status.to_string(),
            prompt: t.prompt.clone(),
            repo: t.repo_root.to_string_lossy().into_owned(),
            branch: t.branch.clone(),
            worktree: t
                .worktree
                .as_ref()
                .map(|w| w.to_string_lossy().into_owned()),
            base_commit: t.base_commit.clone(),
            agent: t.agent_pin.clone(),
            reason: t.reason.clone(),
            permission_mode: t.permissions.to_string(),
            resume_at: opt_time(t.resume_at),
            created_at: time_text(t.created_at),
            updated_at: time_text(t.updated_at),
            unattended: t.unattended,
            sandbox: t.backend == openchef_core::Backend::Sandbox,
            workspace: t.workspace.to_string(),
            conversation: t.conversation,
            unmerged: false,
        }
    }
}

/// The wire form of a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepWire {
    /// From 1.
    pub index: u32,
    /// Its title.
    pub title: String,
    /// Its status.
    pub status: String,
    /// Its verification command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// Feedback turns so far.
    pub retries: u32,
    /// The commit that recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

impl From<&Step> for StepWire {
    fn from(s: &Step) -> Self {
        Self {
            index: s.index,
            title: s.title.clone(),
            status: s.status.to_string(),
            verify: s.verify.clone(),
            retries: s.retries,
            commit: s.verified_commit.clone(),
        }
    }
}

/// The wire form of an attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptWire {
    /// Its id.
    pub id: i64,
    /// The step.
    pub step: u32,
    /// What the agent does (`implement`, `review`, …); older daemons send none.
    #[serde(default = "implement_role")]
    pub role: String,
    /// The agent.
    pub agent: String,
    /// The CLI it runs on (`claude`, `codex`, `agy`); older daemons send none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub runtime: String,
    /// The model passed to the CLI; empty for the CLI's default or from older daemons.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Its pool.
    pub pool: String,
    /// Its status.
    pub status: String,
    /// How it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Started (RFC 3339).
    pub started_at: String,
    /// Ended (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

impl From<&Attempt> for AttemptWire {
    fn from(a: &Attempt) -> Self {
        Self {
            id: a.id,
            step: a.step_index,
            role: a.role.to_string(),
            agent: a.agent.clone(),
            runtime: a.runtime.clone(),
            model: a.model.clone(),
            pool: a.pool.clone(),
            status: a.status.to_string(),
            outcome: a.outcome.clone(),
            started_at: time_text(a.started_at),
            ended_at: opt_time(a.ended_at),
        }
    }
}

fn implement_role() -> String {
    openchef_core::AttemptRole::Implement.to_string()
}

/// The wire form of one review finding in one round (§7.5, D-038).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingWire {
    /// The step reviewed; 0 for the plan council and the integration audit.
    pub step: u32,
    /// `council`, `review` or `audit`; older daemons send none (see
    /// [`FindingWire::phase`]).
    #[serde(default, rename = "phase", skip_serializing_if = "String::is_empty")]
    pub phase_name: String,
    /// The attempt (reviewer, critic, auditor) that raised it; none for a failing
    /// verification or from older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<i64>,
    /// The review round, from 1.
    pub round: u32,
    /// The reviewer's id for it (`F1`), stable across rounds.
    pub id: String,
    /// `blocker`, `major` or `nit`.
    pub severity: String,
    /// The file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// The contract it breaks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<String>,
    /// What is wrong.
    pub claim: String,
    /// Why the reviewer thinks so.
    pub evidence: String,
    /// The suggested change.
    pub fix: String,
    /// `open`, `fixed`, `disputed` or `nit`.
    pub status: String,
    /// A rebuttal's evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl FindingWire {
    /// Which debate raised it: the sent phase, else what the step implies (older
    /// daemons had only the council at step 0).
    #[must_use]
    pub fn phase(&self) -> &str {
        match (self.phase_name.as_str(), self.step) {
            ("", 0) => "council",
            ("", _) => "review",
            (p, _) => p,
        }
    }
}

/// The result of `task/get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDetail {
    /// The task.
    pub task: TaskWire,
    /// Its steps.
    pub steps: Vec<StepWire>,
    /// Its attempts.
    pub attempts: Vec<AttemptWire>,
    /// Review findings, every round, in step and round order; older daemons send none.
    #[serde(default)]
    pub findings: Vec<FindingWire>,
    /// Debate turns spent (§7.5); older daemons send none.
    #[serde(default)]
    pub debate_turns: u32,
    /// The task's debate budget; 0 from older daemons.
    #[serde(default)]
    pub debate_budget: u32,
    /// An engine run is in progress.
    pub driving: bool,
    /// What Chef did to the task and why (D-046); older daemons send none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chef: Vec<ChefActionWire>,
}

/// One of Chef's actions on a task (D-046).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefActionWire {
    /// When (RFC 3339).
    pub at: String,
    /// Chef's agent.
    pub agent: String,
    /// The tool.
    pub tool: String,
    /// Its target and reason.
    pub message: String,
}

/// Whether a task in `status` no longer produces events by itself: it ended or waits
/// for the user. A watch of a `waiting_quota` task also stops here; the task wakes
/// later and can be watched again.
#[must_use]
pub fn finished(status: &str) -> bool {
    !matches!(status, "running" | "reviewing" | "planning")
}

/// How a `waiting_quota` task's wait reads: a full pool waits for a free session,
/// not for a quota reset (#503).
#[must_use]
pub fn wait_label(reason: &str) -> &'static str {
    // shortcut: matches the router's "<pool> is full (n/m sessions)"; read a typed
    // wait reason instead once the wire carries one.
    if reason.contains(" is full (") {
        "waiting for a free session"
    } else {
        "waiting for quota"
    }
}

impl Client {
    /// Tasks, newest first.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn list(&self, p: &ListParams) -> Result<Vec<TaskWire>, Error> {
        self.call(METHOD_TASK_LIST, p).await
    }

    /// One task.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn get(&self, id: &str) -> Result<TaskDetail, Error> {
        self.call(METHOD_TASK_GET, TaskParams { id: id.to_owned() })
            .await
    }

    /// Cancels a task.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn cancel(&self, id: &str) -> Result<TaskWire, Error> {
        self.call(METHOD_TASK_CANCEL, TaskParams { id: id.to_owned() })
            .await
    }

    /// Restarts a task that needs attention or waits for quota.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn retry(&self, id: &str) -> Result<TaskWire, Error> {
        self.call(METHOD_TASK_RETRY, TaskParams { id: id.to_owned() })
            .await
    }

    /// Brings a done task's branch into the user's current branch.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn merge(&self, id: &str) -> Result<MergeResult, Error> {
        self.call(METHOD_TASK_MERGE, TaskParams { id: id.to_owned() })
            .await
    }

    /// Puts a finished folder task's folder back as it was before the task.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn undo(&self, id: &str) -> Result<UndoResult, Error> {
        self.call(METHOD_TASK_UNDO, TaskParams { id: id.to_owned() })
            .await
    }

    /// Starts watching a task; live events arrive as notifications.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn watch(&self, p: &WatchParams) -> Result<WatchResult, Error> {
        self.call(METHOD_TASK_WATCH, p).await
    }

    /// Ends a watch.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn unwatch(&self, id: &str) -> Result<(), Error> {
        self.call::<serde_json::Value>(METHOD_TASK_UNWATCH, TaskParams { id: id.to_owned() })
            .await
            .map(drop)
    }
}

/// What the daemon said when it refused a call, without the transport's prefix
/// (`api: task/undo: json-rpc error -32010: `); any other error as it reads.
#[must_use]
pub fn friendly(e: &Error) -> String {
    if let Error::Rpc(openchef_runtime::linerpc::Error::Rpc { error, .. }) = e {
        return error.message.clone();
    }
    e.to_string()
}
