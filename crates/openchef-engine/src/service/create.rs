//! Creating tasks: `run` and `pipeline`, with the checks a request passes first.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Service {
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
                "bypassPermissions in an unattended task needs the sandbox: nothing would stop or ask about anything".into(),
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
            conversation: req.conversation,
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
            model_pin: req.model.filter(|m| !m.is_empty()),
            needs: req.needs,
            chef_pick: req.chef_pick,
            base_branch: req.base_branch.clone(),
            council: req.council && kind == Kind::Pipeline,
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
            builds_on: Vec::new(),
            cli: None,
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
}
