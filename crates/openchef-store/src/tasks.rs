//! Tasks and steps.
//!
//! Every state change is a compare-and-set on the state the caller believes the row is
//! in, checked against the `openchef-core` state machine and committed before the caller
//! performs the side effect it authorizes (write-ahead rule, §11).

use openchef_core::{
    Capability, Kind, StateMachine as _, Step, StepStatus, Task, TaskId, TaskStatus, validate_plan,
};
use rusqlite::{OptionalExtension as _, Row, Transaction, params};
use time::OffsetDateTime;

use crate::sql::{
    cas_failed, exec_one, folder_key, format_time, non_empty, opt_path_text, parse_enum,
    parse_opt_time, parse_time, path_text, terminal_sql,
};
use crate::{Error, Store};

/// Selects tasks for [`Store::tasks`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TaskFilter {
    /// Only tasks that are not done, failed or cancelled.
    pub active: bool,
    /// At most this many tasks.
    pub limit: Option<u32>,
}

/// A folder tasks ran in: OpenChef's memory of the user's projects (D-053).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    /// The folder (a task's `repo_root`, or a conversation's folder).
    pub path: std::path::PathBuf,
    /// How many tasks ran there.
    pub tasks: u32,
    /// When the last of them was created.
    pub last_used: OffsetDateTime,
}

/// Fields a task transition may set alongside its new status.
#[derive(Debug, Clone, Default)]
pub struct TaskChange {
    /// Why the task needs attention, failed or was cancelled, or what a done one left
    /// open (D-137); cleared on any other move.
    pub reason: Option<String>,
    /// Required when moving to `waiting_quota`; cleared on any other move.
    pub resume_at: Option<OffsetDateTime>,
    /// Records that the user approved the plan themselves (#309); only ever set, never
    /// cleared.
    pub plan_approved_by_user: bool,
}

/// Fields a step transition may set alongside its new status.
#[derive(Debug, Clone, Default)]
pub struct StepChange {
    /// Required when moving to `verified`.
    pub verified_commit: Option<String>,
    /// Counts a verification failure fed back to the agent (`running → running`).
    pub count_retry: bool,
}

pub(crate) const TASK_COLUMNS: &str = "id, kind, status, prompt, repo_root, base_commit, mode, backend, importance, \
     permission_mode, agent_pin, branch, worktree, resume_at, reason, created_at, updated_at, unattended, workspace, verify, plan_approved_by_user, conversation_id, model_pin, needs, council, chef_pick, base_branch";

const STEP_COLUMNS: &str = "task_id, idx, title, prompt, files, verify, importance, status, retries, verified_commit, updated_at, builds_on, cli";

pub(crate) fn scan_task(r: &Row<'_>) -> Result<Task, Error> {
    let text = |i: usize| -> Result<String, Error> { Ok(r.get::<_, String>(i)?) };
    let opt = |i: usize| -> Result<Option<String>, Error> { Ok(r.get::<_, Option<String>>(i)?) };
    Ok(Task {
        id: parse_enum("tasks.id", &text(0)?)?,
        kind: parse_enum("tasks.kind", &text(1)?)?,
        status: parse_enum("tasks.status", &text(2)?)?,
        prompt: text(3)?,
        repo_root: text(4)?.into(),
        base_commit: opt(5)?,
        mode: parse_enum("tasks.mode", &text(6)?)?,
        backend: parse_enum("tasks.backend", &text(7)?)?,
        importance: parse_enum("tasks.importance", &text(8)?)?,
        permissions: parse_enum("tasks.permission_mode", &text(9)?)?,
        agent_pin: opt(10)?,
        branch: opt(11)?,
        worktree: opt(12)?.map(Into::into),
        resume_at: parse_opt_time("tasks.resume_at", opt(13)?.as_deref())?,
        reason: opt(14)?,
        created_at: parse_time("tasks.created_at", &text(15)?)?,
        updated_at: parse_time("tasks.updated_at", &text(16)?)?,
        unattended: r.get::<_, i64>(17)? != 0,
        workspace: parse_enum("tasks.workspace", &text(18)?)?,
        verify: opt(19)?,
        plan_approved_by_user: r.get::<_, i64>(20)? != 0,
        conversation: r.get(21)?,
        model_pin: opt(22)?,
        needs: opt(23)?
            .as_deref()
            .map_or_else(|| Ok(Vec::new()), parse_needs)?,
        council: r.get::<_, i64>(24)? != 0,
        chef_pick: r.get::<_, i64>(25)? != 0,
        base_branch: opt(26)?,
    })
}

/// `audio,image`; `None` for no needs.
fn format_needs(needs: &[Capability]) -> Option<String> {
    (!needs.is_empty()).then(|| {
        needs
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>()
            .join(",")
    })
}

fn parse_needs(text: &str) -> Result<Vec<Capability>, Error> {
    text.split(',')
        .filter(|c| !c.is_empty())
        .map(|c| parse_enum("tasks.needs", c))
        .collect()
}

pub(crate) fn scan_step(r: &Row<'_>) -> Result<Step, Error> {
    let files: String = r.get(4)?;
    let builds_on: String = r.get(11)?;
    Ok(Step {
        task_id: parse_enum("steps.task_id", &r.get::<_, String>(0)?)?,
        index: r.get(1)?,
        title: r.get(2)?,
        prompt: r.get(3)?,
        files: parse_files(&files)?,
        builds_on: serde_json::from_str(&builds_on).map_err(|_| Error::Corrupt {
            column: "steps.builds_on",
            value: builds_on,
        })?,
        cli: r.get(12)?,
        verify: r.get(5)?,
        importance: parse_enum("steps.importance", &r.get::<_, String>(6)?)?,
        status: parse_enum("steps.status", &r.get::<_, String>(7)?)?,
        retries: r.get(8)?,
        verified_commit: r.get(9)?,
        updated_at: parse_time("steps.updated_at", &r.get::<_, String>(10)?)?,
    })
}

/// A step's files as the `files` column holds them.
pub(crate) fn parse_files(files: &str) -> Result<Vec<String>, Error> {
    serde_json::from_str(files).map_err(|_| Error::Corrupt {
        column: "steps.files",
        value: files.to_owned(),
    })
}

pub(crate) fn insert_step(
    tx: &Transaction<'_>,
    id: &TaskId,
    s: &Step,
    now: &str,
) -> Result<(), Error> {
    let files = serde_json::to_string(&s.files)
        .map_err(|e| Error::Invalid(format!("step {} files: {e}", s.index)))?;
    let builds_on = serde_json::to_string(&s.builds_on)
        .map_err(|e| Error::Invalid(format!("step {} builds_on: {e}", s.index)))?;
    let _ = tx.execute(
        "INSERT INTO steps (task_id, idx, title, prompt, files, verify, importance, status, retries, \
         verified_commit, updated_at, builds_on, cli) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            id.as_str(),
            s.index,
            s.title,
            s.prompt,
            files,
            s.verify.as_deref().and_then(non_empty),
            s.importance.as_str(),
            s.status.as_str(),
            s.retries,
            s.verified_commit.as_deref().and_then(non_empty),
            now,
            builds_on,
            s.cli.as_deref().and_then(non_empty)
        ],
    )?;
    Ok(())
}

pub(crate) fn read_task(tx: &Transaction<'_>, id: &TaskId) -> Result<Task, Error> {
    tx.query_row(
        &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
        [id.as_str()],
        |r| Ok(scan_task(r)),
    )
    .optional()?
    .ok_or_else(|| Error::NotFound(format!("task {id}")))?
}

/// Fails with `Conflict` unless the task is running or reviewing.
pub(crate) fn require_active(tx: &Transaction<'_>, id: &str) -> Result<(), Error> {
    let got: Option<String> = tx
        .query_row("SELECT status FROM tasks WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    let got = got.ok_or_else(|| Error::NotFound(format!("task {id}")))?;
    if parse_enum::<TaskStatus>("tasks.status", &got)?.is_active() {
        Ok(())
    } else {
        Err(Error::Conflict {
            entity: "task",
            key: id.to_owned(),
            want: "running or reviewing".to_owned(),
            got,
        })
    }
}

impl Store {
    /// Inserts a new task and its steps in one transaction and returns them with their
    /// timestamps set. A run task has exactly one step; a pipeline task has none until its
    /// plan is stored.
    pub async fn create_task(
        &self,
        mut task: Task,
        mut steps: Vec<Step>,
    ) -> Result<(Task, Vec<Step>), Error> {
        task.validate()?;
        if task.status != task.kind.initial_status() {
            return Err(Error::Invalid(format!(
                "{} task must start {}, not {}",
                task.kind,
                task.kind.initial_status(),
                task.status
            )));
        }
        match task.kind {
            Kind::Run if steps.len() != 1 => {
                return Err(Error::Invalid(format!(
                    "run task needs exactly one step, got {}",
                    steps.len()
                )));
            }
            Kind::Pipeline if !steps.is_empty() => {
                return Err(Error::Invalid(
                    "pipeline steps come from its plan".to_owned(),
                ));
            }
            Kind::Run | Kind::Pipeline => {}
        }
        if !steps.is_empty() {
            validate_plan(&steps)?;
        }
        let repo_root = path_text("repository root", &task.repo_root)?;
        let worktree = opt_path_text("worktree", task.worktree.as_ref())?;
        let now = self.now();
        task.created_at = now;
        task.updated_at = now;
        for s in &mut steps {
            s.task_id = task.id.clone();
            s.updated_at = now;
        }
        self.write(move |tx| {
            let stamp = format_time(now);
            let _ = tx.execute(
                &format!("INSERT INTO tasks ({TASK_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)"),
                params![
                    task.id.as_str(),
                    task.kind.as_str(),
                    task.status.as_str(),
                    task.prompt,
                    repo_root,
                    task.base_commit.as_deref().and_then(non_empty),
                    task.mode.as_str(),
                    task.backend.as_str(),
                    task.importance.as_str(),
                    task.permissions.as_str(),
                    task.agent_pin.as_deref().and_then(non_empty),
                    task.branch.as_deref().and_then(non_empty),
                    worktree,
                    task.resume_at.map(format_time),
                    task.reason.as_deref().and_then(non_empty),
                    stamp,
                    stamp,
                    i64::from(task.unattended),
                    task.workspace.as_str(),
                    task.verify.as_deref().and_then(non_empty),
                    i64::from(task.plan_approved_by_user),
                    task.conversation,
                    task.model_pin.as_deref().and_then(non_empty),
                    format_needs(&task.needs),
                    i64::from(task.council),
                    i64::from(task.chef_pick),
                    task.base_branch.as_deref().and_then(non_empty)
                ],
            )?;
            for s in &steps {
                insert_step(tx, &task.id, s, &stamp)?;
            }
            Ok((task, steps))
        })
        .await
    }

    /// One task.
    pub async fn task(&self, id: &TaskId) -> Result<Task, Error> {
        let id = id.clone();
        self.read(move |c| {
            c.query_row(
                &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE id = ?1"),
                [id.as_str()],
                |r| Ok(scan_task(r)),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("task {id}")))?
        })
        .await
    }

    /// Tasks, newest first.
    pub async fn tasks(&self, filter: TaskFilter) -> Result<Vec<Task>, Error> {
        let mut sql = format!("SELECT {TASK_COLUMNS} FROM tasks");
        if filter.active {
            sql.push_str(" WHERE status NOT IN ");
            sql.push_str(&terminal_sql());
        }
        sql.push_str(" ORDER BY created_at DESC, id");
        if let Some(limit) = filter.limit {
            sql.push_str(" LIMIT ");
            sql.push_str(&limit.to_string());
        }
        self.read(move |c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([], |r| Ok(scan_task(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// The tasks of a conversation that changed their status since `since`, with nothing
    /// of Chef's after it there, oldest first: a daemon that stopped may not have told
    /// Chef. A line of OpenChef's own counts when it names the task.
    ///
    /// # Errors
    ///
    /// When the database fails or holds a malformed task.
    pub async fn untold(&self, since: OffsetDateTime) -> Result<Vec<Task>, Error> {
        self.read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {TASK_COLUMNS} FROM tasks WHERE conversation_id IS NOT NULL AND \
                 updated_at >= ?1 AND NOT EXISTS (\
                 SELECT 1 FROM messages m WHERE m.role = 'chef' AND \
                 m.conversation_id = tasks.conversation_id AND m.at >= tasks.updated_at AND \
                 (m.line = 0 OR instr(m.text, tasks.id) > 0)) ORDER BY updated_at, id"
            ))?;
            let rows = stmt.query_map([format_time(since)], |r| Ok(scan_task(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// The folders tasks ran in or the user talked to Chef about (#458: Chef does small
    /// work itself, D-089), most recently used first, at most `limit`. Times share one
    /// fixed-width format, so the newest is the largest text.
    ///
    /// # Errors
    ///
    /// When the database fails or holds a malformed time.
    pub async fn folders(&self, limit: u32) -> Result<Vec<FolderRow>, Error> {
        self.read(move |c| {
            // One row per folder, in its newest spelling.
            let mut stmt = c.prepare(&format!(
                "SELECT path, SUM(n), MAX(last) FROM ( \
                   SELECT repo_root AS path, COUNT(*) AS n, MAX(created_at) AS last \
                   FROM tasks GROUP BY repo_root \
                   UNION ALL \
                   SELECT c.folder, 0, MAX(m.at) FROM conversations c \
                   JOIN messages m ON m.conversation_id = c.id AND m.role = 'user' \
                   GROUP BY c.folder \
                 ) GROUP BY {} ORDER BY MAX(last) DESC, path LIMIT ?1",
                folder_key("path")
            ))?;
            let rows = stmt.query_map([limit], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            rows.map(|r| {
                let (path, tasks, last) = r?;
                Ok(FolderRow {
                    path: path.into(),
                    tasks,
                    last_used: parse_time("folders.last_used", &last)?,
                })
            })
            .collect()
        })
        .await
    }

    /// Moves a task from `from` to `to` and returns it. Moving to done requires every
    /// step verified and no attempt running. Leaving the active states stops the task's
    /// work in the same transaction, so nothing the engine does afterwards is authorized:
    /// running attempts end (cancelled on cancel, interrupted otherwise), turns in flight
    /// end interrupted and running steps go back to pending. Sessions stay recorded until
    /// their processes are gone; the caller stops them and calls `close_session`.
    pub async fn transition_task(
        &self,
        id: &TaskId,
        from: TaskStatus,
        to: TaskStatus,
        mut change: TaskChange,
    ) -> Result<Task, Error> {
        from.check_transition(to)?;
        if to == TaskStatus::WaitingQuota && change.resume_at.is_none() {
            return Err(Error::Invalid(
                "waiting_quota needs a resume time".to_owned(),
            ));
        }
        if to != TaskStatus::WaitingQuota {
            change.resume_at = None;
        }
        if !matches!(
            to,
            // A wait keeps its reason too: a full pool is not a quota reset (#503).
            TaskStatus::NeedsAttention
                | TaskStatus::Done
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::WaitingQuota
        ) {
            change.reason = None;
        }
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            let ok = exec_one(
                tx,
                "UPDATE tasks SET status = ?1, reason = ?2, resume_at = ?3, updated_at = ?4 WHERE id = ?5 AND status = ?6",
                params![
                    to.as_str(),
                    change.reason.as_deref().and_then(non_empty),
                    change.resume_at.map(format_time),
                    now,
                    id.as_str(),
                    from.as_str()
                ],
            )?;
            if !ok {
                return Err(cas_failed(tx, "task", id.as_str(), from.as_str(), "SELECT status FROM tasks WHERE id = ?1", [id.as_str()]));
            }
            if change.plan_approved_by_user {
                let _one = tx.execute(
                    "UPDATE tasks SET plan_approved_by_user = 1 WHERE id = ?1",
                    [id.as_str()],
                )?;
            }
            if to == TaskStatus::Done {
                require_finished(tx, &id)?;
            }
            if !to.is_active() {
                stop_work(tx, &id, to, &now)?;
            }
            read_task(tx, &id)
        })
        .await
    }

    /// Says on a done task that its goal was not reached, and why (D-137). The status
    /// stays: the work is finished, and it may be merged or taken back as before.
    ///
    /// # Errors
    ///
    /// [`Error::Conflict`] when the task is not done.
    pub async fn note_done(&self, id: &TaskId, note: &str) -> Result<Task, Error> {
        let (id, note) = (id.clone(), note.to_owned());
        self.write(move |tx| {
            if !exec_one(
                tx,
                "UPDATE tasks SET reason = ?1 WHERE id = ?2 AND status = 'done'",
                params![non_empty(&note), id.as_str()],
            )? {
                return Err(cas_failed(
                    tx,
                    "task",
                    id.as_str(),
                    TaskStatus::Done.as_str(),
                    "SELECT status FROM tasks WHERE id = ?1",
                    [id.as_str()],
                ));
            }
            read_task(tx, &id)
        })
        .await
    }

    /// Stores a pipeline task's plan, replacing any earlier version (approval may edit
    /// it). The task must be planning or awaiting approval and every step fresh.
    pub async fn set_plan(&self, id: &TaskId, mut steps: Vec<Step>) -> Result<Vec<Step>, Error> {
        validate_plan(&steps)?;
        if let Some(s) = steps.iter().find(|s| {
            s.status != StepStatus::Pending || s.retries != 0 || s.verified_commit.is_some()
        }) {
            return Err(Error::Invalid(format!(
                "plan of {id}: step {} is not a fresh pending step",
                s.index
            )));
        }
        let now = self.now();
        for s in &mut steps {
            s.task_id = id.clone();
            s.updated_at = now;
        }
        let id = id.clone();
        self.write(move |tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT kind, status FROM tasks WHERE id = ?1",
                    [id.as_str()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let (kind, status) = row.ok_or_else(|| Error::NotFound(format!("task {id}")))?;
            if kind != Kind::Pipeline.as_str() {
                return Err(Error::Invalid(format!(
                    "plan of {id}: {kind} task has no plan"
                )));
            }
            if status != TaskStatus::Planning.as_str()
                && status != TaskStatus::AwaitingApproval.as_str()
            {
                return Err(Error::Conflict {
                    entity: "task",
                    key: id.to_string(),
                    want: "planning or awaiting_approval".to_owned(),
                    got: status,
                });
            }
            let _ = tx.execute("DELETE FROM steps WHERE task_id = ?1", [id.as_str()])?;
            let stamp = format_time(now);
            for s in &steps {
                insert_step(tx, &id, s, &stamp)?;
            }
            Ok(steps)
        })
        .await
    }

    /// Records the branch, worktree, base commit and base branch of a task's workspace. It is written
    /// before the worktree is created, so a crash in between leaves a record of the path
    /// to clean up. The task must not be terminal.
    pub async fn set_workspace(
        &self,
        id: &TaskId,
        branch: &str,
        worktree: &std::path::Path,
        base_commit: &str,
        base_branch: Option<&str>,
    ) -> Result<(), Error> {
        if branch.is_empty() || worktree.as_os_str().is_empty() || base_commit.is_empty() {
            return Err(Error::Invalid(
                "workspace needs branch, worktree and base commit".to_owned(),
            ));
        }
        let (id, branch, base) = (id.clone(), branch.to_owned(), base_commit.to_owned());
        let worktree = path_text("worktree", worktree)?;
        let onto = base_branch.and_then(non_empty).map(str::to_owned);
        let now = format_time(self.now());
        self.write(move |tx| {
            let ok = exec_one(
                tx,
                &format!(
                    "UPDATE tasks SET branch = ?1, worktree = ?2, base_commit = ?3, updated_at = ?4, \
                     base_branch = ?6 WHERE id = ?5 AND status NOT IN {}",
                    terminal_sql()
                ),
                params![branch, worktree, base, now, id.as_str(), onto],
            )?;
            if ok {
                Ok(())
            } else {
                Err(cas_failed(tx, "task", id.as_str(), "not terminal", "SELECT status FROM tasks WHERE id = ?1", [id.as_str()]))
            }
        })
        .await
    }

    /// Moves a task that runs on the host into the OS sandbox (D-085). One way: nothing
    /// moves a task out of the sandbox. `false` when it already was there or is
    /// finished.
    pub async fn sandbox_task(&self, id: &TaskId) -> Result<bool, Error> {
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            exec_one(
                tx,
                &format!(
                    "UPDATE tasks SET backend = 'sandbox', updated_at = ?1 \
                     WHERE id = ?2 AND backend = 'local' AND status NOT IN {}",
                    terminal_sql()
                ),
                params![now, id.as_str()],
            )
        })
        .await
    }

    /// Adds `item` to the request of a task that is not over, under `heading`, which the
    /// first one brings. `false` when the task is over or unknown.
    pub async fn amend_request(
        &self,
        id: &TaskId,
        heading: &'static str,
        item: String,
    ) -> Result<bool, Error> {
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            exec_one(
                tx,
                &format!(
                    "UPDATE tasks SET prompt = prompt || \
                     CASE WHEN instr(prompt, ?1) > 0 THEN '' ELSE ?1 END || ?2, updated_at = ?3 \
                     WHERE id = ?4 AND status NOT IN {}",
                    terminal_sql()
                ),
                params![heading, item, now, id.as_str()],
            )
        })
        .await
    }

    /// Replaces a task's own verification command (#460: Chef edits it with the plan);
    /// `None` or an empty command drops it. `false` for an unknown task.
    pub async fn set_verify(&self, id: &TaskId, verify: Option<String>) -> Result<bool, Error> {
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            exec_one(
                tx,
                "UPDATE tasks SET verify = ?1, updated_at = ?2 WHERE id = ?3",
                params![verify.as_deref().and_then(non_empty), now, id.as_str()],
            )
        })
        .await
    }

    /// Replaces the verification command `old` with `new` wherever the task has it, as its
    /// own and on the steps still to verify (#627). The user approved the plan with the old
    /// one, so the plan no longer counts as approved by them. `false` when it has it nowhere.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn replace_verify(&self, id: &TaskId, old: &str, new: &str) -> Result<bool, Error> {
        let (id, old, new) = (id.clone(), old.to_owned(), new.to_owned());
        let now = format_time(self.now());
        self.write(move |tx| {
            let mut changed = 0;
            for sql in [
                "UPDATE tasks SET verify = ?1, updated_at = ?2 WHERE id = ?3 AND verify = ?4",
                "UPDATE steps SET verify = ?1, updated_at = ?2 WHERE task_id = ?3 AND verify = ?4 AND status <> 'verified'",
            ] {
                changed += tx.execute(sql, params![new, now, id.as_str(), old])?;
            }
            if changed > 0 {
                let _one = tx.execute(
                    "UPDATE tasks SET plan_approved_by_user = 0 WHERE id = ?1",
                    params![id.as_str()],
                )?;
            }
            Ok(changed > 0)
        })
        .await
    }

    /// Moves a task to another agent or model of Chef's choice (D-108). An agent the user
    /// pinned stays, as the user's: Chef only named it again.
    pub async fn set_chef_pick(
        &self,
        id: &TaskId,
        agent: Option<String>,
        model: Option<String>,
    ) -> Result<bool, Error> {
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            exec_one(
                tx,
                "UPDATE tasks SET agent_pin = CASE WHEN chef_pick = 0 THEN COALESCE(agent_pin, ?1) ELSE ?1 END, \
                 model_pin = CASE WHEN chef_pick = 0 AND agent_pin IS NOT NULL THEN COALESCE(?2, model_pin) ELSE ?2 END, \
                 chef_pick = CASE WHEN chef_pick = 0 AND agent_pin IS NOT NULL THEN 0 ELSE 1 END, \
                 updated_at = ?3 WHERE id = ?4",
                params![
                    agent.as_deref().and_then(non_empty),
                    model.as_deref().and_then(non_empty),
                    now,
                    id.as_str()
                ],
            )
        })
        .await
    }

    /// Records that the user wants to be asked before `id` is merged.
    pub async fn set_ask_first(&self, id: &TaskId) -> Result<bool, Error> {
        let id = id.clone();
        self.write(move |tx| {
            exec_one(
                tx,
                "UPDATE tasks SET ask_first = 1 WHERE id = ?1",
                params![id.as_str()],
            )
        })
        .await
    }

    /// Whether the user wants to be asked before `id` is merged.
    pub async fn ask_first(&self, id: &TaskId) -> Result<bool, Error> {
        let id = id.clone();
        self.read(move |c| {
            Ok(c.query_row(
                "SELECT ask_first FROM tasks WHERE id = ?1",
                [id.as_str()],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// Records that `id` brings in the change of `original`, whose merge conflicted.
    pub async fn set_combines(&self, id: &TaskId, original: &TaskId) -> Result<bool, Error> {
        let (id, original) = (id.clone(), original.clone());
        self.write(move |tx| {
            exec_one(
                tx,
                "UPDATE tasks SET combines = ?1 WHERE id = ?2",
                params![original.as_str(), id.as_str()],
            )
        })
        .await
    }

    /// Whether task `id` only brings in the change of another one ([`Self::set_combines`]).
    pub async fn combines_another(&self, id: &TaskId) -> Result<bool, Error> {
        let id = id.clone();
        self.read(move |c| {
            Ok(c.query_row(
                "SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ?1 AND combines IS NOT NULL)",
                [id.as_str()],
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// The done tasks that brought in the change of `original`, newest first.
    pub async fn combined_by(&self, original: &TaskId) -> Result<Vec<Task>, Error> {
        let original = original.clone();
        self.read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {TASK_COLUMNS} FROM tasks WHERE combines = ?1 AND status = 'done' \
                 ORDER BY created_at DESC"
            ))?;
            let rows = stmt.query_map([original.as_str()], |r| Ok(scan_task(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// A task's steps in order.
    pub async fn steps(&self, id: &TaskId) -> Result<Vec<Step>, Error> {
        let id = id.clone();
        self.read(move |c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {STEP_COLUMNS} FROM steps WHERE task_id = ?1 ORDER BY idx"
            ))?;
            let rows = stmt.query_map([id.as_str()], |r| Ok(scan_step(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// Moves a step from `from` to `to` and returns it. The task must be active: steps
    /// only change while the engine drives the task. A failed step the user retries
    /// (`failed → pending`) starts with a fresh retry budget (#253).
    pub async fn transition_step(
        &self,
        id: &TaskId,
        index: u32,
        from: StepStatus,
        to: StepStatus,
        change: StepChange,
    ) -> Result<Step, Error> {
        let key = format!("{id}/{index}");
        // `running → running` is not a state change; it is only allowed to count a retry.
        if from != to || !change.count_retry {
            from.check_transition(to)?;
        }
        if change.count_retry && (from != StepStatus::Running || to != StepStatus::Running) {
            return Err(Error::Invalid(format!(
                "step {key}: a retry keeps the step running"
            )));
        }
        let commit = change.verified_commit.filter(|c| !c.is_empty());
        if to == StepStatus::Verified && commit.is_none() {
            return Err(Error::Invalid(format!(
                "step {key}: a verified step needs its commit"
            )));
        }
        if to != StepStatus::Verified && commit.is_some() {
            return Err(Error::Invalid(format!(
                "step {key}: only a verified step has a commit"
            )));
        }
        let retry = u32::from(change.count_retry);
        let id = id.clone();
        let now = format_time(self.now());
        self.write(move |tx| {
            require_active(tx, id.as_str())?;
            let ok = exec_one(
                tx,
                "UPDATE steps SET status = ?1, \
                 retries = CASE WHEN ?7 = 'failed' THEN 0 ELSE retries + ?2 END, \
                 verified_commit = COALESCE(?3, verified_commit), \
                 updated_at = ?4 WHERE task_id = ?5 AND idx = ?6 AND status = ?7",
                params![
                    to.as_str(),
                    retry,
                    commit,
                    now,
                    id.as_str(),
                    index,
                    from.as_str()
                ],
            )?;
            if !ok {
                return Err(cas_failed(
                    tx,
                    "step",
                    &key,
                    from.as_str(),
                    "SELECT status FROM steps WHERE task_id = ?1 AND idx = ?2",
                    params![id.as_str(), index],
                ));
            }
            tx.query_row(
                &format!("SELECT {STEP_COLUMNS} FROM steps WHERE task_id = ?1 AND idx = ?2"),
                params![id.as_str(), index],
                |r| Ok(scan_step(r)),
            )?
        })
        .await
    }
}

/// Rejects done while a step is unverified or an attempt still runs.
pub(crate) fn require_finished(tx: &Transaction<'_>, id: &TaskId) -> Result<(), Error> {
    let (steps, unverified, running): (i64, i64, i64) = tx.query_row(
        "SELECT (SELECT COUNT(*) FROM steps WHERE task_id = ?1), \
                (SELECT COUNT(*) FROM steps WHERE task_id = ?1 AND status <> 'verified'), \
                (SELECT COUNT(*) FROM attempts WHERE task_id = ?1 AND status = 'running')",
        [id.as_str()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if steps == 0 || unverified > 0 {
        return Err(Error::Invalid(format!(
            "task {id}: done needs every step verified ({unverified} of {steps} are not)"
        )));
    }
    if running > 0 {
        return Err(Error::Invalid(format!(
            "task {id}: done while an attempt is running"
        )));
    }
    Ok(())
}

/// Ends a task's in-flight work when it leaves the active states.
pub(crate) fn stop_work(
    tx: &Transaction<'_>,
    id: &TaskId,
    to: TaskStatus,
    now: &str,
) -> Result<(), Error> {
    let end = if to == TaskStatus::Cancelled {
        "cancelled"
    } else {
        "interrupted"
    };
    let outcome = format!("task {to}");
    let _ = tx.execute(
        "UPDATE turns SET status = 'interrupted', outcome = ?1, ended_at = ?2 WHERE status = 'sent' AND session_id IN \
         (SELECT s.id FROM sessions s JOIN attempts a ON a.id = s.attempt_id WHERE a.task_id = ?3)",
        params![outcome, now, id.as_str()],
    )?;
    let _ = tx.execute(
        "UPDATE attempts SET status = ?1, outcome = ?2, ended_at = ?3 WHERE task_id = ?4 AND status = 'running'",
        params![end, outcome, now, id.as_str()],
    )?;
    let _ = tx.execute(
        "UPDATE steps SET status = 'pending', updated_at = ?1 WHERE task_id = ?2 AND status = 'running'",
        params![now, id.as_str()],
    )?;
    Ok(())
}
