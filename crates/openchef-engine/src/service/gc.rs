//! Pruning what finished tasks leave behind (#252): their worktrees, shadows, event
//! logs and the rows that only grow. The task and step rows stay, so history and
//! reports keep working; a worktree whose work is not merged is never removed.

use std::path::{Path, PathBuf};

use openchef_core::{StateMachine as _, Task, TaskId, Workspace};
use openchef_gitws::Repo;
use time::Duration;

use super::{Error, Service};

/// Time-based rows are kept at least this long whatever the window: the monthly API
/// budget reads this month's spend.
const ROWS_AT_LEAST: Duration = Duration::days(31);

/// How long the build output of a task whose work is not merged stays.
const BUILDS_FOR: Duration = Duration::days(1);

/// What [`Service::gc`] prunes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GcOptions {
    /// A finished task older than this many days is pruned; 0 prunes nothing.
    pub days: u32,
    /// Each pool keeps this many of its newest step costs (admission estimates).
    pub keep_costs: u32,
    /// Only report what would go.
    pub dry_run: bool,
}

/// What [`Service::gc`] removed, or would remove on a dry run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GcReport {
    /// The finished tasks older than the window.
    pub tasks: Vec<TaskId>,
    /// The folders removed: worktrees, shadows, event logs.
    pub removed: Vec<PathBuf>,
    /// Worktrees kept, with why (work not merged).
    pub kept: Vec<(TaskId, String)>,
    /// The table rows removed.
    pub rows: openchef_store::Pruned,
}

impl Service {
    /// Prunes what the done, failed and cancelled tasks older than `o.days` left behind:
    /// their event logs, shadows and turns, Chef's actions on them, and their worktrees
    /// once the work is merged or changed nothing; plus chat messages, step costs, spend
    /// and Chef's moves from before the window (at least 31 days). The build output in the
    /// worktrees of the others goes a day after they finished.
    ///
    /// # Errors
    ///
    /// Store failures. A folder that cannot be removed is reported as kept.
    pub async fn gc(&self, o: GcOptions) -> Result<GcReport, Error> {
        if o.days == 0 {
            return Ok(GcReport::default());
        }
        let now = self.inner.now();
        let before = now - Duration::days(i64::from(o.days));
        let tasks = self.inner.store.finished_before(before).await?;
        let cfg = &self.inner.engine.cfg;
        let mut report = GcReport::default();
        for t in &tasks {
            // Pruning many tasks takes a while; one of them may work again by now.
            if !self.inner.store.task(&t.id).await?.status.is_terminal() {
                continue;
            }
            report.tasks.push(t.id.clone());
            let mut folders = vec![cfg.session_root.join(t.id.as_str())];
            if t.workspace != Workspace::Git {
                let shadow = crate::engine::shadow_dir(cfg, &t.id);
                let mut control = shadow.clone().into_os_string();
                control.push(".control");
                folders.extend([shadow, PathBuf::from(control)]);
            }
            for dir in folders.into_iter().filter(|d| d.exists()) {
                match remove(&dir, o.dry_run) {
                    Ok(()) => report.removed.push(dir),
                    Err(why) => report.kept.push((t.id.clone(), why)),
                }
            }
            if t.workspace == Workspace::Git {
                // Merged also when another task brought its change in (D-123).
                let landed = self.inner.landed(t).await.is_some();
                worktrees(t, landed, o.dry_run, &mut report).await;
            }
        }
        for t in &self.inner.store.finished_before(now - BUILDS_FOR).await? {
            if !report.tasks.contains(&t.id) {
                builds(t, o.dry_run, &mut report).await;
            }
        }
        let rows_before = before.min(now - ROWS_AT_LEAST);
        report.rows = self
            .inner
            .store
            .prune(report.tasks.clone(), rows_before, o.keep_costs, o.dry_run)
            .await?;
        Ok(report)
    }
}

/// Removes `dir` and what it holds, unless `dry_run`.
fn remove(dir: &Path, dry_run: bool) -> Result<(), String> {
    if dry_run {
        return Ok(());
    }
    std::fs::remove_dir_all(dir).map_err(|e| format!("remove {}: {e}", dir.display()))
}

/// `t`'s worktree and its team steps' (`<task>.step-N`, D-041) that exist, with their
/// branches.
fn folders(t: &Task) -> Vec<(PathBuf, String)> {
    let Some(main) = t.worktree.clone().filter(|_| t.workspace == Workspace::Git) else {
        return Vec::new();
    };
    let id = t.id.as_str();
    let mut all = vec![(main.clone(), format!("openchef/{id}"))];
    if let Some(dir) = main.parent()
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        let prefix = format!("{id}.step-");
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(n) = name.strip_prefix(&prefix) {
                all.push((e.path(), format!("openchef/{id}-step-{n}")));
            }
        }
    }
    all.retain(|(path, _)| path.exists());
    all
}

/// Removes the build output in the worktrees of the finished task `t`: a build makes it
/// again, and in a large project it is gigabytes per task. The rest of them stays.
pub(super) async fn builds(t: &Task, dry_run: bool, report: &mut GcReport) {
    let all = folders(t);
    if all.is_empty() {
        return;
    }
    let Ok(repo) = Repo::open(&t.repo_root).await else {
        return;
    };
    for (path, branch) in all {
        let found = match repo.open_worktree(&path, &branch).await {
            Ok(wt) => wt.build_output().await,
            Err(e) => Err(e),
        };
        // One that git cannot read is the prune's to report.
        for dir in found.unwrap_or_default() {
            let to_go = dir.clone();
            let gone = tokio::task::spawn_blocking(move || remove(&to_go, dry_run)).await;
            match gone {
                Ok(Ok(())) => report.removed.push(dir),
                Ok(Err(why)) => report.kept.push((t.id.clone(), why)),
                Err(e) => report.kept.push((t.id.clone(), e.to_string())),
            }
        }
    }
}

/// Removes `t`'s worktrees with their branches, when its work is merged or changed
/// nothing; a repository that is gone holds nothing to merge into, so its leftover
/// folders go.
async fn worktrees(t: &Task, landed: bool, dry_run: bool, report: &mut GcReport) {
    let all = folders(t);
    let (Some((main, _)), id) = (all.first().cloned(), t.id.as_str()) else {
        return;
    };
    let Ok(repo) = Repo::open(&t.repo_root).await else {
        for (path, _) in all {
            match remove(&path, dry_run) {
                Ok(()) => report.removed.push(path),
                Err(why) => report.kept.push((t.id.clone(), why)),
            }
        }
        return;
    };
    if !landed && !safe_to_remove(t, &repo).await {
        report.kept.push((
            t.id.clone(),
            format!(
                "{}: its work is not merged (openchef merge {id})",
                main.display()
            ),
        ));
        return;
    }
    for (path, branch) in all {
        if let Some(why) = unsaved(&repo, &path, &branch).await {
            report
                .kept
                .push((t.id.clone(), format!("{}: {why}", path.display())));
            continue;
        }
        let gone = if dry_run {
            Ok(())
        } else {
            repo.remove_worktree(&path, &branch, true)
                .await
                .map_err(|e| e.to_string())
        };
        match gone {
            Ok(()) => report.removed.push(path),
            Err(why) => report.kept.push((t.id.clone(), why)),
        }
    }
}

/// Why the worktree at `path` holds work that no commit has: what a failed or cancelled
/// task left, or the user's own edit there.
async fn unsaved(repo: &Repo, path: &Path, branch: &str) -> Option<String> {
    let changed = match repo.open_worktree(path, branch).await {
        Ok(wt) => wt.changed_for_commit().await,
        Err(e) => Err(e),
    };
    match changed {
        Ok(files) if files.is_empty() => None,
        Ok(files) => Some(format!(
            "{} is in no commit; delete the folder if you do not need it",
            files.join(", ")
        )),
        Err(e) => Some(e.to_string()),
    }
}

/// Whether `t`'s branch changes no file since its base: removing it loses nothing. A
/// merged one (by any means, #288) the caller knows already.
async fn safe_to_remove(t: &Task, repo: &Repo) -> bool {
    let Some(branch) = t.branch.as_deref() else {
        return false;
    };
    match t.base_commit.as_deref() {
        Some(base) => repo
            .changed_files(base, branch)
            .await
            .is_ok_and(|files| files.is_empty()),
        None => false,
    }
}
