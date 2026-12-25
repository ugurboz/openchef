//! The service's shared state and the work behind its public methods.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Inner {
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn now(&self) -> OffsetDateTime {
        self.now
            .as_ref()
            .map_or_else(OffsetDateTime::now_utc, |c| c())
    }

    pub(super) async fn report(&self, id: &TaskId) -> Result<Report, Error> {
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
        if r.merge.is_some() && crate::engine::changed_nothing(&self.engine.cfg, &task).await {
            r.merge = Some(report::Merge::Nothing);
        } else if let Some(report::Merge::Branch { branch, .. }) = &r.merge
            && let Some((into, with)) = self.landed(&task).await
        {
            r.merge = Some(report::Merge::Merged {
                branch: branch.clone(),
                into,
                with,
            });
        }
        if matches!(
            r.merge,
            Some(report::Merge::Branch { .. } | report::Merge::Merged { .. })
        ) {
            r.hooks_skipped = commit_hooks(&task).await;
        }
        Ok(r)
    }

    /// The branch that holds `t`'s change and, when another task brought it in after a
    /// merge conflict, that task: `t`'s own branch is never merged then.
    pub(super) async fn landed(&self, t: &Task) -> Option<(String, Option<TaskId>)> {
        if let Some(into) = merged_into(t, t.branch.as_deref()?).await {
            return Some((into, None));
        }
        // Work a deferred turn added after that task began is not in its change.
        let repo = Repo::open(&t.repo_root).await.ok()?;
        let tip = repo.committed_at(t.branch.as_deref()?).await.unwrap_or(0);
        // That task's merge can conflict as well, and so on.
        let mut left = self.store.combined_by(&t.id).await.ok()?;
        while let Some(by) = left.pop() {
            // Nor is it in what brought in that task's change.
            if tip > by.created_at.unix_timestamp() {
                continue;
            }
            if let Some(branch) = by.branch.as_deref()
                && let Some(into) = merged_into(&by, branch).await
            {
                return Some((into, Some(by.id)));
            }
            left.extend(self.store.combined_by(&by.id).await.ok()?);
        }
        None
    }

    /// What a task changed, from where it began to its last finished step.
    pub(super) async fn diff(&self, id: &TaskId) -> Result<String, Error> {
        /// A longer patch is for an editor, not for a box in the terminal.
        const LIMIT: usize = 200_000;
        let t = self.store.task(id).await?;
        let untracked = || Error::Invalid(format!("OpenChef keeps no changes for task {id}"));
        let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
        let base = t.base_commit.as_deref().ok_or_else(untracked)?;
        let mut patch = match (t.workspace, t.branch.as_deref()) {
            (Workspace::Git, Some(branch)) => {
                let repo = Repo::open(&t.repo_root).await.map_err(git)?;
                repo.diff_between(base, branch, LIMIT).await.map_err(git)?
            }
            (Workspace::Folder, _) => {
                match crate::engine::open_shadow(&self.engine.cfg, &t.id, &t.repo_root)? {
                    Some(Tracked::Shadow(wt)) => wt.diff_from(base, LIMIT).await.map_err(git)?,
                    Some(Tracked::Untracked { .. }) | None => return Err(untracked()),
                }
            }
            (Workspace::Git | Workspace::Plain, _) => return Err(untracked()),
        };
        // Cut between characters: at most three bytes short of the limit.
        if patch.len() + 3 >= LIMIT {
            patch.push_str("\n… the rest is not shown: the change is too long\n");
        }
        Ok(patch)
    }

    /// Tells the user an unattended task reached a final state (§21.4): done, failed
    /// or needing attention, which an engine run ends in. Each state is told once.
    pub(super) async fn tell_final(&self, t: &Task) {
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

    pub(super) fn status_event(&self, id: &TaskId, status: TaskStatus, message: &str) {
        let mut ev = Event::new(id, self.now(), EventKind::TaskStatus);
        ev.status = Some(status.to_string());
        ev.message = (!message.is_empty()).then(|| message.to_owned());
        self.sink.publish(ev);
    }

    /// Refuses the sandbox for work in a whole home or root folder: it could write
    /// everywhere in it. A git task works in its own checkout.
    pub(super) fn can_bound(&self, workspace: Workspace, folder: &Path) -> Result<(), Error> {
        let home = self.engine.cfg.user_home.as_deref();
        if workspace == Workspace::Git || !openchef_gitws::is_root(folder, home) {
            return Ok(());
        }
        Err(Error::Invalid(format!(
            "--sandbox cannot bound {}: a sandbox in a whole home or root folder could \
             write everywhere in it",
            folder.display()
        )))
    }

    /// Where a request works (D-049): a git repository, or a folder outside any, which
    /// gets no shadow yet; a repository without a commit has nothing to branch from and
    /// counts as a folder. A folder is refused when another active task works in it or
    /// around it (each would take the other's edits, and undo them), when it holds
    /// OpenChef's own files, and for `--sandbox` when it is a whole home or root folder,
    /// which the sandbox would leave entirely writable.
    pub(super) async fn locate(
        &self,
        id: &TaskId,
        dir: &Path,
        mode: Mode,
        sandbox: bool,
    ) -> Result<(Located, Option<Admission<'_>>), Error> {
        match Repo::open(dir).await {
            Ok(repo) if repo.head().await.is_ok() => {
                return Ok((Located::Git(repo.root), None));
            }
            Ok(_) | Err(openchef_gitws::Error::NotRepository { .. }) => {}
            Err(e) => return Err(Error::Invalid(e.to_string())),
        }
        if mode == Mode::Team {
            return Err(Error::Invalid(
                "team mode needs a git repository with a commit: its workers work in separate \
                 checkouts"
                    .into(),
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
        if sandbox {
            self.can_bound(Workspace::Folder, &folder)?;
        }
        let admission = self.folder_for(id, &folder).await?;
        Ok((Located::Folder(folder), Some(admission)))
    }

    /// Claims `folder` for task `id`, unless another task works in it or around it.
    pub(super) async fn folder_for(
        &self,
        id: &TaskId,
        folder: &Path,
    ) -> Result<Admission<'_>, Error> {
        // Claimed before the store is read: a request that claims after another's row
        // is written sees that row, one that claims before it sees the claim.
        let admission = self.admit(id, folder)?;
        let active = self
            .store
            .tasks(TaskFilter {
                active: true,
                limit: None,
            })
            .await?;
        if let Some(t) = active.iter().find(|t| {
            t.id != *id
                && t.workspace != Workspace::Git
                && (t.repo_root.starts_with(folder) || folder.starts_with(&t.repo_root))
        }) {
            return Err(folder_busy(&t.id, &t.repo_root));
        }
        Ok(admission)
    }

    /// Claims `folder` for request `id`, unless another request being admitted works in
    /// it or around it.
    pub(super) fn admit(&self, id: &TaskId, folder: &Path) -> Result<Admission<'_>, Error> {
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
    pub(super) async fn track(
        &self,
        id: &TaskId,
        located: &Located,
        kind: Kind,
    ) -> Result<Workspace, Error> {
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

    pub(super) fn permissions(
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
    pub(super) async fn awaiting(&self, id: &TaskId) -> Result<Task, Error> {
        let t = self.store.task(id).await?;
        if t.status != TaskStatus::AwaitingApproval {
            return Err(Error::Invalid(format!(
                "task {id} is {}; only a plan awaiting approval can be approved, edited or rejected",
                t.status
            )));
        }
        Ok(t)
    }

    pub(super) async fn approve(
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
    pub(super) async fn resume_status(&self, t: &Task) -> Result<TaskStatus, Error> {
        if t.kind == Kind::Pipeline && self.store.steps(&t.id).await?.is_empty() {
            Ok(TaskStatus::Planning)
        } else {
            Ok(TaskStatus::Running)
        }
    }

    /// Starts an engine run for a task unless one is in progress.
    pub(super) fn drive(self: &Arc<Self>, id: &TaskId) {
        let token = {
            let mut st = self.state();
            if st.stopped {
                return;
            }
            if st.running.contains_key(id) {
                let _first = st.again.insert(id.clone());
                return;
            }
            let token = CancellationToken::new();
            drop(st.running.insert(id.clone(), token.clone()));
            token
        };
        let (inner, id) = (Arc::clone(self), id.clone());
        drop(self.tracker.spawn(async move {
            let result = inner.engine.run(&id, &token).await;
            let (stopped, again) = {
                let mut st = inner.state();
                drop(st.running.remove(&id));
                (st.stopped, st.again.remove(&id))
            };
            let ok = match result {
                Ok(()) => true,
                Err(crate::engine::Error::Shutdown) if stopped => return, // recovery resumes it
                Err(crate::engine::Error::Shutdown) => false, // its cancelled turn ended
                Err(e) => {
                    let mut ev = Event::new(&id, inner.now(), EventKind::Notice);
                    ev.message = Some(format!("run failed: {e}"));
                    inner.sink.publish(ev);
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
                    inner.sink.publish(ev);
                }
            } else if t.status.is_active() && (ok || again) && !stopped {
                // A retry or approval landed while this run was still cleaning up: its
                // drive was a no-op, so run again. A pipeline without a plan is retried
                // to planning, not running (#269). A failed run nobody asked for again is
                // not restarted here, or a persistent error would spin; the next start
                // recovers it.
                inner.drive(&id);
            }
        }));
    }

    /// Wakes a `waiting_quota` task at its resume time.
    pub(super) fn schedule(self: &Arc<Self>, id: &TaskId, at: Option<OffsetDateTime>) {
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
            let task = inner.store.task(&id).await.ok();
            let to = match &task {
                Some(t) => inner.resume_status(t).await.unwrap_or(TaskStatus::Running),
                None => TaskStatus::Running,
            };
            let why = wake_reason(task.as_ref().and_then(|t| t.reason.as_deref()));
            match inner
                .store
                .transition_task(&id, TaskStatus::WaitingQuota, to, TaskChange::default())
                .await
            {
                Ok(_) => {
                    inner.status_event(&id, to, why);
                    inner.drive(&id);
                }
                Err(e) if e.is_conflict() => {}
                Err(e) => {
                    let mut ev = Event::new(&id, inner.now(), EventKind::Notice);
                    ev.message = Some(format!("wake after quota reset failed: {e}"));
                    inner.sink.publish(ev);
                }
            }
        }));
    }
}

/// What a task waking from `waiting_quota` says, by why it waited (#503): a full pool
/// is tried again, nothing was reset.
fn wake_reason(waited: Option<&str>) -> &'static str {
    // shortcut: matches the router's "<pool> is full (n/m sessions)"; a typed wait
    // reason on the task would replace it (#503).
    if waited.is_some_and(|r| r.contains(" is full (")) {
        "trying again for a free session"
    } else {
        "quota reset; resuming"
    }
}

/// How many processes of a previous daemon were killed. A failure does not stop
/// recovery, but it is reported (#206): such a process may still be writing into a
/// worktree that a resumed task now works in too.
pub(super) fn leftovers_killed(
    result: Result<usize, crate::engine::Error>,
    on_fail: &OnFail,
) -> usize {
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
pub(super) async fn merged_into(t: &Task, branch: &str) -> Option<String> {
    let repo = Repo::open(&t.repo_root).await.ok()?;
    let mut places: Vec<String> = t.base_branch.iter().cloned().collect();
    let open = repo
        .current_branch()
        .await
        .unwrap_or_else(|| "HEAD".to_owned());
    if !places.contains(&open) {
        places.push(open);
    }
    for at in places {
        let squashed = match t.base_commit.as_deref() {
            Some(base) => repo.holds_task(&at, base, t.id.as_str(), branch).await,
            None => Ok(false),
        };
        if repo.contains(&at, branch).await.unwrap_or(false) || squashed.unwrap_or(false) {
            return Some(at);
        }
    }
    None
}

/// `v` without surrounding blanks; `None` when nothing is left.
pub(super) fn trimmed(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// The commit and merge hooks of a git task's repository, which none of its commits
/// ran (#575); empty for a folder task or when the repository cannot be read.
pub(super) async fn commit_hooks(t: &Task) -> Vec<String> {
    if t.workspace != Workspace::Git {
        return Vec::new();
    }
    match Repo::open(&t.repo_root).await {
        Ok(repo) => repo.commit_hooks().await,
        Err(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::wake_reason;

    /// #503: a task that waited for a free session is not told its quota reset.
    #[test]
    fn a_session_wait_does_not_wake_as_a_quota_reset() {
        assert_eq!(
            wake_reason(Some("haiku: claude is full (2/2 sessions)")),
            "trying again for a free session"
        );
        assert_eq!(
            wake_reason(Some("claude is out of quota")),
            "quota reset; resuming"
        );
        assert_eq!(wake_reason(None), "quota reset; resuming");
    }
}
