//! Taking a task's work in: merge into the user's checkout, or undo a folder task.

#[allow(clippy::wildcard_imports)]
use super::*;

impl Service {
    /// Brings a finished task's branch into the branch it began on (`openchef merge`,
    /// §8.2, D-110), or into the open one when that is gone or unknown; the returned
    /// task's `base_branch` names it. A fast-forward when possible, else a merge commit;
    /// a conflict is aborted and reported. The one request that writes the user's
    /// working tree.
    ///
    /// # Errors
    ///
    /// `None` for a folder task (D-049): its work is already in place.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] unless the task is done, on a detached HEAD or a tree with
    /// changes to the same files, or when git fails.
    pub async fn merge(&self, id: &TaskId) -> Result<(Task, Option<Merged>), Error> {
        self.merge_as(id, &[]).await
    }

    /// [`Service::merge`] as the commits Chef chose (D-078): each [`MergePart`] becomes
    /// one commit holding the steps up to its `through_step`; the last one also holds
    /// the rest. No parts: one commit named after the task, listing its steps. The
    /// step commits stay on the task's branch; the user's branch gets only these.
    ///
    /// # Errors
    ///
    /// As [`Service::merge`]; [`Error::Invalid`] for parts out of order, an empty
    /// message, or a step number the branch has no commit up to.
    pub async fn merge_as(
        &self,
        id: &TaskId,
        parts: &[MergePart],
    ) -> Result<(Task, Option<Merged>), Error> {
        let mut t = self.inner.store.task(id).await?;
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
        if let Some((into, Some(by))) = self.inner.landed(&t).await {
            return Err(Error::Invalid(format!(
                "the change of task {id} is in {into} already: task {by} brought it in"
            )));
        }
        let repo = Repo::open(&t.repo_root)
            .await
            .map_err(|e| Error::Invalid(e.to_string()))?;
        let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
        let Some(base) = t.base_commit.clone() else {
            return Err(Error::Invalid(format!("task {id} has no base commit")));
        };
        let steps = self.inner.store.steps(id).await?;
        let commits = repo
            .step_commits(&base, &branch, id.as_str())
            .await
            .map_err(git)?;
        let onto = match t.base_branch.take() {
            Some(b) if repo.branch_head(&b).await.is_some() => Some(b),
            Some(_) | None => repo.current_branch().await,
        };
        // Merged before: only what a deferred turn added since is new, as one commit.
        let at = onto.as_deref().unwrap_or("HEAD");
        let before = repo
            .merged_up_to(at, &base, id.as_str(), &branch)
            .await
            .map_err(git)?;
        let (from, parts) = match before {
            Some(last) => (last, &parts[parts.len().saturating_sub(1)..]),
            None => (base, parts),
        };
        let plan = squash_plan(&t, &steps, &commits, &branch, parts)?;
        let tip = repo.squash(&from, &plan).await.map_err(git)?;
        let message = format!("Merge OpenChef task {id}: {}", super::title(&t.prompt));
        let merged = match &onto {
            Some(b) => repo.merge_onto(b, &tip, &message).await,
            None => repo.merge_squashed(&tip, &message).await,
        }
        .map_err(git)?;
        t.base_branch = onto;
        if matches!(merged, Merged::FastForward(_) | Merged::Merge(_))
            && !self.inner.engine.cfg.keep_finished
        {
            let task = t.clone();
            // Gigabytes take a while; what fails goes with the daily prune.
            drop(tokio::spawn(async move {
                super::gc::builds(&task, false, &mut GcReport::default()).await;
            }));
        }
        Ok((t, Some(merged)))
    }

    /// Records that the user wants to be asked before task `id` is merged (D-125).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn set_ask_first(&self, id: &TaskId) -> Result<(), Error> {
        let _set = self.inner.store.set_ask_first(id).await?;
        Ok(())
    }

    /// Whether the user wants to be asked before task `id` is merged.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn ask_first(&self, id: &TaskId) -> Result<bool, Error> {
        Ok(self.inner.store.ask_first(id).await?)
    }

    /// Records that task `id` brings in the change of `original`, whose merge conflicted:
    /// once `id` is merged, `original` is.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn combines(&self, id: &TaskId, original: &TaskId) -> Result<(), Error> {
        let _set = self.inner.store.set_combines(id, original).await?;
        Ok(())
    }

    /// Takes a merged git task's change out of its branch again (D-116).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a task that did not work in a git repository or whose
    /// change is not in the branch by itself; as [`Service::merge`].
    pub async fn take_back(&self, id: &TaskId) -> Result<(Task, Merged), Error> {
        let mut t = self.inner.store.task(id).await?;
        let (Workspace::Git, Some(base)) = (t.workspace, t.base_commit.clone()) else {
            return Err(Error::Invalid(format!("task {id} was never merged")));
        };
        let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
        let repo = Repo::open(&t.repo_root).await.map_err(git)?;
        let onto = match t.base_branch.take() {
            Some(b) if repo.branch_head(&b).await.is_some() => Some(b),
            Some(_) | None => repo.current_branch().await,
        };
        let back = repo
            .take_back(
                onto.as_deref(),
                &base,
                id.as_str(),
                &super::title(&t.prompt),
            )
            .await
            .map_err(git)?;
        t.base_branch = onto;
        Ok((t, back))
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
    /// without a shadow, a finished task's folder changed since, a later task's work in the
    /// folder, or a folder grown past the size guard (the copy kept first would hash it,
    /// #105); git failures.
    pub async fn undo(&self, id: &TaskId) -> Result<Undone, Error> {
        let t = self.inner.store.task(id).await?;
        match t.workspace {
            Workspace::Folder => {}
            Workspace::Git => {
                return Err(Error::Invalid(format!(
                    "task {id} worked on its own branch, and undo is for tasks that worked in the folder itself; if it was merged, ask Chef to take the change back"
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
        let _alone = self.inner.folder_for(id, &t.repo_root).await?;
        let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
        let changed = wt.changed().await.map_err(git)?;
        // A folder that is as the task left it holds no other task's work.
        if t.status != TaskStatus::Done || !changed.is_empty() {
            self.none_since(&t).await?;
        }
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
}

impl Service {
    /// Refuses to undo folder task `t` while another task has left work there since it
    /// began: undo puts the whole folder back, so that work would go too.
    async fn none_since(&self, t: &Task) -> Result<(), Error> {
        let all = openchef_store::TaskFilter {
            active: false,
            limit: None,
        };
        for later in self.inner.store.tasks(all).await? {
            if later.id == t.id
                || later.workspace != Workspace::Folder
                || !(later.repo_root.starts_with(&t.repo_root)
                    || t.repo_root.starts_with(&later.repo_root))
            {
                continue;
            }
            let id = &later.id;
            let shadow = crate::engine::open_shadow(&self.inner.engine.cfg, id, &later.repo_root)?;
            let (Some(Tracked::Shadow(wt)), Some(base)) = (shadow, &later.base_commit) else {
                continue;
            };
            let git = |e: openchef_gitws::Error| Error::Invalid(e.to_string());
            let left = if later.created_at < t.created_at {
                // Of an older task only what a deferred turn added since.
                wt.committed_at().await.map_err(git)? > t.created_at.unix_timestamp()
                    && wt.changed_since(base).await.map_err(git)?
            } else {
                // An undone task is back on its base.
                wt.changed_since(base).await.map_err(git)?
                    || (later.status != TaskStatus::Done
                        && !wt.changed().await.map_err(git)?.is_empty())
            };
            if left {
                return Err(Error::Invalid(format!(
                    "task {id} worked in this folder later, and undo would take its work out \
                     too; undo {id} first"
                )));
            }
        }
        Ok(())
    }
}

/// One commit Chef asks for when it merges a task (D-078).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergePart {
    /// The last step it holds, from 1.
    pub through_step: u32,
    /// Its message: a subject line, then an optional body.
    pub message: String,
}

/// The commits a merge makes from `parts`, each ending with the task's trailer so a
/// squashed task is still known as merged (#288).
fn squash_plan(
    t: &Task,
    steps: &[Step],
    commits: &[(u32, String)],
    branch: &str,
    parts: &[MergePart],
) -> Result<Vec<openchef_gitws::SquashCommit>, Error> {
    let trailer = |message: &str| {
        format!(
            "{}\n\n{}: {}\n",
            message.trim(),
            openchef_gitws::TRAILER_TASK,
            t.id
        )
    };
    if parts.is_empty() {
        let mut message = super::title(&t.prompt);
        if steps.len() > 1 {
            message.push('\n');
            for s in steps {
                message.push_str("\n- ");
                message.push_str(s.title.lines().next().unwrap_or("").trim());
            }
        }
        return Ok(vec![openchef_gitws::SquashCommit {
            through: branch.to_owned(),
            message: trailer(&message),
        }]);
    }
    let mut out = Vec::with_capacity(parts.len());
    let mut after = 0;
    for (i, p) in parts.iter().enumerate() {
        if p.through_step <= after {
            return Err(Error::Invalid(format!(
                "merge parts must go up in step order; {} after {after}",
                p.through_step
            )));
        }
        if p.message.trim().is_empty() {
            return Err(Error::Invalid(format!(
                "merge part {} has no message",
                i + 1
            )));
        }
        after = p.through_step;
        let through = if i + 1 == parts.len() {
            // The last commit holds everything, an appended audit fix step included.
            branch.to_owned()
        } else {
            commits
                .iter()
                .rev()
                .find(|(s, _)| *s <= p.through_step)
                .map(|(_, sha)| sha.clone())
                .ok_or_else(|| {
                    Error::Invalid(format!("no step up to {} has a commit", p.through_step))
                })?
        };
        out.push(openchef_gitws::SquashCommit {
            through,
            message: trailer(&p.message),
        });
    }
    Ok(out)
}
