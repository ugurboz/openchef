//! `team` mode (§8.1, D-041, D-150): independent steps run side by side, each in its own worker
//! worktree, and a merge queue integrates finished steps into the task's integration
//! branch one at a time (rebase → verify → fast-forward).
//!
//! The coordinator keeps no state of its own: a step is integrated when the integration
//! branch has its commit, finished when its step branch has one, and otherwise its
//! worker resumes the step as `isolated` would (§5.3).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use openchef_core::{AttemptRole, AttemptStatus, Step, StepStatus, Task, TaskStatus, TurnKind};
use openchef_gitws::{Rebased, Repo, Worktree};
use openchef_store::StepChange;
use time::OffsetDateTime;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::engine::{Error, Run, Stop, Worker};
use crate::events::EventKind;
use crate::prompts::{Rejected, integration_prompt, short};

/// Whether two scopes can touch the same file: equal paths, one a directory prefix of
/// the other, or either unscoped (it may touch anything).
fn overlaps(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return true;
    }
    let norm = |p: &String| {
        let p = p.trim_start_matches("./").trim_end_matches('/');
        if p == "." {
            String::new()
        } else {
            p.to_owned()
        }
    };
    a.iter().map(norm).any(|x| {
        b.iter().map(norm).any(|y| {
            x == y
                || x.is_empty()
                || y.is_empty()
                || y.strip_prefix(&x).is_some_and(|r| r.starts_with('/'))
                || x.strip_prefix(&y).is_some_and(|r| r.starts_with('/'))
        })
    })
}

/// For every step, the earlier steps it waits for: those it builds on, and those whose
/// scopes overlap its own.
pub(crate) fn dependencies(steps: &[Step]) -> Vec<Vec<usize>> {
    (0..steps.len())
        .map(|j| {
            (0..j)
                .filter(|&i| {
                    steps[j].builds_on.contains(&steps[i].index)
                        || overlaps(&steps[i].files, &steps[j].files)
                })
                .collect()
        })
        .collect()
}

/// Why the queue would not integrate a finished step.
enum Rejection {
    /// The rebase conflicted in these files.
    Conflict(Vec<String>),
    /// Verification failed on top of the integration branch.
    Verify(crate::verify::Outcome),
}

/// How a worker's run on a step ended.
struct Outcome {
    i: usize,
    /// `Ok(Ok(()))`: committed on its branch; `Ok(Err(stop))`: the step stopped.
    result: Result<Result<(), Stop>, Error>,
}

/// The coordinator's view of the steps during one run.
#[derive(Default)]
struct Board {
    /// Steps a worker is on.
    running: BTreeSet<usize>,
    /// Finished steps waiting for the queue, in the order they finished.
    queue: VecDeque<usize>,
    /// Steps that stopped (failed, out of quota, an error): they and their dependents
    /// do not run again in this run.
    stopped: BTreeSet<usize>,
    /// Why, in the order they stopped.
    stops: Vec<Stop>,
    /// Times the queue sent a step back.
    rejections: BTreeMap<usize, u32>,
}

impl Run<'_> {
    /// Works on a `team` task's steps until all are integrated (`true`) or the task is
    /// parked (`false`).
    pub(crate) async fn drive_team(&mut self) -> Result<bool, Error> {
        let repo = Repo::open(&self.task.repo_root).await?;
        let deps = dependencies(&self.steps);
        let mut board = Board::default();
        self.recover_team(&repo, &mut board).await?;
        let workers = self.shutdown.child_token();
        let mut set: JoinSet<Outcome> = JoinSet::new();
        let result = self
            .schedule(&repo, &deps, &mut board, &workers, &mut set)
            .await;
        // Never leave a worker behind: stop the ones still running and wait for them,
        // so no agent outlives the run (they resume on the next one).
        workers.cancel();
        while set.join_next().await.is_some() {}
        result?;
        if self.steps.iter().all(|s| s.status == StepStatus::Verified) {
            return Ok(true);
        }
        let stop = park_reason(&board.stops).unwrap_or_else(|| Stop {
            status: TaskStatus::NeedsAttention,
            reason: "some steps could not run".into(),
            resume_at: None,
        });
        self.park(stop.status, &stop.reason, stop.resume_at).await?;
        Ok(false)
    }

    /// Adopts what a previous run left: steps already on the integration branch become
    /// verified, steps whose branch has their commit wait for the queue.
    async fn recover_team(&mut self, repo: &Repo, board: &mut Board) -> Result<(), Error> {
        for i in 0..self.steps.len() {
            if self.steps[i].status == StepStatus::Verified {
                continue;
            }
            let index = self.steps[i].index;
            let integrated = self
                .worktree()?
                .find_step_commit(self.base_commit(), self.task.id.as_str(), index)
                .await?
                .is_some();
            if integrated {
                let left = self.running_attempt(index).await?;
                self.adopt_commit(i, left.as_ref()).await?;
                continue;
            }
            let (path, branch) = self.worker_paths(repo, index);
            if !path.exists() {
                continue;
            }
            let wt = repo
                .create_worktree(&path, &branch, self.base_commit())
                .await?;
            if wt
                .find_step_commit(self.base_commit(), self.task.id.as_str(), index)
                .await?
                .is_some()
            {
                let left = self.running_attempt(index).await?;
                if let Some(a) = left {
                    drop(self.settle(&a).await?);
                    self.store()
                        .end_attempt(a.id, AttemptStatus::Succeeded, "committed before a restart")
                        .await?;
                }
                if self.steps[i].status != StepStatus::Running {
                    if self.steps[i].status == StepStatus::Failed {
                        self.step_to(i, StepStatus::Pending, StepChange::default())
                            .await?;
                    }
                    self.step_to(i, StepStatus::Running, StepChange::default())
                        .await?;
                }
                board.queue.push_back(i);
            }
        }
        Ok(())
    }

    /// The scheduling loop: start ready steps, integrate finished ones, collect workers.
    async fn schedule(
        &mut self,
        repo: &Repo,
        deps: &[Vec<usize>],
        board: &mut Board,
        workers: &CancellationToken,
        set: &mut JoinSet<Outcome>,
    ) -> Result<(), Error> {
        let limit = self.e.cfg.limits.team_workers.max(1);
        loop {
            while board.running.len() < limit {
                let Some(j) = self.next_ready(deps, board) else {
                    break;
                };
                self.spawn_worker(repo, j, None, workers, set).await?;
                let _new = board.running.insert(j);
            }
            if let Some(j) = board.queue.pop_front() {
                self.integrate(repo, j, board, workers, set).await?;
                continue;
            }
            if set.is_empty() {
                return Ok(());
            }
            let joined = tokio::select! {
                j = set.join_next() => j,
                () = self.shutdown.cancelled() => return Err(Error::Shutdown),
            };
            let Some(joined) = joined else {
                continue;
            };
            let Outcome { i, result } = joined
                .map_err(|e| Error::Session(format!("a team worker stopped unexpectedly: {e}")))?;
            let _was = board.running.remove(&i);
            // The worker moved its step in the store; read it back.
            self.reload_step(i).await?;
            match result {
                Ok(Ok(())) => board.queue.push_back(i),
                Ok(Err(stop)) => self.stopped(i, board, stop),
                Err(e) if e.stopped() => return Err(e),
                Err(Error::Shutdown) => return Err(Error::Shutdown),
                Err(e) => {
                    // A cancel ends the attempts under the workers, whose next write then
                    // fails: the task stopped, not this step.
                    self.ensure_active().await?;
                    let reason = format!("step {}: {e}", self.steps[i].index);
                    self.stopped(
                        i,
                        board,
                        Stop {
                            status: TaskStatus::NeedsAttention,
                            reason,
                            resume_at: None,
                        },
                    );
                }
            }
        }
    }

    /// Reads step `i` back from the store, where its worker moved it.
    async fn reload_step(&mut self, i: usize) -> Result<(), Error> {
        let index = self.steps[i].index;
        let fresh = self.store().steps(&self.task.id).await?;
        if let Some(s) = fresh.into_iter().find(|s| s.index == index) {
            self.steps[i] = s;
        }
        Ok(())
    }

    fn stopped(&self, i: usize, board: &mut Board, stop: Stop) {
        let _new = board.stopped.insert(i);
        self.notice(
            self.steps[i].index,
            None,
            format!("stopped: {}; independent steps continue", stop.reason),
        );
        board.stops.push(stop);
    }

    /// The lowest step that is not done, busy or stopped and whose dependencies are all
    /// verified.
    fn next_ready(&self, deps: &[Vec<usize>], board: &Board) -> Option<usize> {
        (0..self.steps.len()).find(|&j| {
            self.steps[j].status != StepStatus::Verified
                && !board.running.contains(&j)
                && !board.queue.contains(&j)
                && !board.stopped.contains(&j)
                && deps[j]
                    .iter()
                    .all(|&d| self.steps[d].status == StepStatus::Verified)
        })
    }

    /// `<worktrees>/<repo>/<task>.step-N` on `openchef/<task>-step-N`: a sibling of the
    /// integration worktree, so every worktree is `<worktrees>/<repo>/<name>` (D-041).
    fn worker_paths(&self, repo: &Repo, index: u32) -> (PathBuf, String) {
        let id = self.task.id.as_str();
        (
            self.e
                .cfg
                .worktree_root
                .join(repo.id())
                .join(format!("{id}.step-{index}")),
            format!("openchef/{id}-step-{index}"),
        )
    }

    /// The worker's copy of the task: its worktree and branch.
    fn worker_task(&self, wt: &Worktree) -> Task {
        let mut t = self.task.clone();
        t.worktree = Some(wt.path.clone());
        t.branch = Some(wt.branch.clone());
        t
    }

    /// Starts a worker on step `j` in its worktree, created from the integration tip. A
    /// step whose implementer was left running keeps its worktree as it is (the attempt
    /// resumes); any other start begins at the tip.
    async fn spawn_worker(
        &mut self,
        repo: &Repo,
        j: usize,
        first: Option<(TurnKind, String)>,
        workers: &CancellationToken,
        set: &mut JoinSet<Outcome>,
    ) -> Result<(), Error> {
        let index = self.steps[j].index;
        let tip = self.worktree()?.head().await?;
        let (path, branch) = self.worker_paths(repo, index);
        let wt = repo.create_worktree(&path, &branch, &tip).await?;
        let carried = self.store().attempts(&self.task.id).await?.iter().any(|a| {
            a.step_index == index
                && a.role == AttemptRole::Implement
                && a.status == AttemptStatus::Running
        });
        if !carried {
            self.ensure_active().await?;
            wt.reset_to(&tip).await?;
        }
        let base = wt.head().await?;
        let task = self.worker_task(&wt);
        let steps = self.steps.clone();
        let engine = self.e.clone();
        let token = workers.clone();
        let _handle = set.spawn(async move {
            let mut r = Run::worker(
                &engine,
                &token,
                task,
                steps,
                wt,
                Worker {
                    base,
                    first,
                    stop: None,
                },
            );
            let index = r.steps[j].index;
            let result = r.run_step(j).await.map(|committed| {
                match (committed, r.worker.and_then(|w| w.stop)) {
                    (_, Some(stop)) => Err(stop),
                    (true, None) => Ok(()),
                    (false, None) => Err(Stop {
                        status: TaskStatus::NeedsAttention,
                        reason: format!("step {index} stopped without a reason"),
                        resume_at: None,
                    }),
                }
            });
            Outcome { i: j, result }
        });
        Ok(())
    }

    /// Integrates finished step `j`: rebase its branch onto the integration branch,
    /// verify it there, fast-forward. A conflict or a failing verification sends the
    /// step back to a worker, at most `max_retries` times.
    async fn integrate(
        &mut self,
        repo: &Repo,
        j: usize,
        board: &mut Board,
        workers: &CancellationToken,
        set: &mut JoinSet<Outcome>,
    ) -> Result<(), Error> {
        let (path, branch) = self.worker_paths(repo, self.steps[j].index);
        let integration = self.worktree()?.clone();
        let wt = repo
            .create_worktree(&path, &branch, self.base_commit())
            .await?;
        self.ensure_active().await?;
        let rejection =
            if let Rebased::Conflict(files) = wt.rebase_onto(&integration.branch).await? {
                Some(Rejection::Conflict(files))
            } else {
                let task = self.worker_task(&wt);
                self.verify_in(&task, &self.steps[j], &wt.path)
                    .await?
                    .filter(|o| !o.passed)
                    .map(Rejection::Verify)
            };
        match rejection {
            None => self.accept(j, &integration, &wt).await,
            Some(r) => {
                let tip = integration.head().await?;
                self.send_back(repo, j, &wt, &tip, &r, board, workers, set)
                    .await
            }
        }
    }

    /// Fast-forwards the integration branch to step `j`'s rebased commit.
    async fn accept(
        &mut self,
        j: usize,
        integration: &Worktree,
        wt: &Worktree,
    ) -> Result<(), Error> {
        let index = self.steps[j].index;
        self.ensure_active().await?;
        let sha = integration.fast_forward(&wt.branch).await?;
        self.step_to(
            j,
            StepStatus::Verified,
            StepChange {
                verified_commit: Some(sha.clone()),
                count_retry: false,
            },
        )
        .await?;
        self.integrated(index, "integrated", &sha);
        let mut ev = self.event(EventKind::StepFinished);
        ev.step = Some(index);
        ev.status = Some(StepStatus::Verified.to_string());
        ev.message = Some(sha);
        self.publish(ev);
        Ok(())
    }

    /// Sends step `j` back to a worker at the integration tip with the rejection and
    /// its saved commit, or fails it when its retries are used up.
    #[allow(
        clippy::too_many_arguments,
        reason = "the coordinator's state is passed down, not shared"
    )]
    async fn send_back(
        &mut self,
        repo: &Repo,
        j: usize,
        wt: &Worktree,
        tip: &str,
        r: &Rejection,
        board: &mut Board,
        workers: &CancellationToken,
        set: &mut JoinSet<Outcome>,
    ) -> Result<(), Error> {
        let index = self.steps[j].index;
        let why = match r {
            Rejection::Conflict(f) => {
                self.integrated(index, "conflict", &f.join(", "));
                Rejected::Conflict(f)
            }
            Rejection::Verify(o) => {
                self.integrated(index, "verify_failed", &o.summary());
                Rejected::Verify(o)
            }
        };
        let n = board.rejections.entry(j).or_insert(0);
        *n += 1;
        let n = *n;
        // Off the branch in either case: a refused commit left there would be queued again
        // when the task is retried.
        let (abs, rel) =
            crate::step::patch_path(wt, &format!("step-{index}-integration-{n}.patch"));
        self.ensure_active().await?;
        let saved = wt.save_head_patch(&abs).await?;
        wt.reset_to(tip).await?;
        let max = self.e.cfg.limits.max_retries;
        if n > max {
            let reason = match r {
                Rejection::Conflict(f) => format!(
                    "step {index}: conflicts with the integrated steps in {} after {max} retries",
                    f.join(", ")
                ),
                Rejection::Verify(o) => format!(
                    "step {index}: verification {} on the integrated steps after {max} retries",
                    o.summary()
                ),
            };
            return self.fail_step(j, board, reason).await;
        }
        self.step_to(
            j,
            StepStatus::Running,
            StepChange {
                verified_commit: None,
                count_retry: true,
            },
        )
        .await?;
        self.notice(
            index,
            None,
            format!("sent back to its agent (retry {n} of {max})"),
        );
        let msg = integration_prompt(
            &self.task,
            &self.steps[j],
            self.total(),
            tip,
            &why,
            saved.then_some(rel.as_str()),
        );
        self.spawn_worker(repo, j, Some((TurnKind::Retry, msg)), workers, set)
            .await?;
        let _new = board.running.insert(j);
        Ok(())
    }

    /// Fails step `j` for good in this run; independent steps continue.
    async fn fail_step(
        &mut self,
        j: usize,
        board: &mut Board,
        reason: String,
    ) -> Result<(), Error> {
        self.step_to(j, StepStatus::Failed, StepChange::default())
            .await?;
        let mut ev = self.event(EventKind::StepFinished);
        ev.step = Some(self.steps[j].index);
        ev.status = Some(StepStatus::Failed.to_string());
        ev.message = Some(reason.clone());
        self.publish(ev);
        self.stopped(
            j,
            board,
            Stop {
                status: TaskStatus::NeedsAttention,
                reason,
                resume_at: None,
            },
        );
        Ok(())
    }

    /// Publishes `step_integrated`: `status` is `integrated` (message: the commit),
    /// `conflict` (the files) or `verify_failed` (the summary).
    fn integrated(&self, index: u32, status: &str, message: &str) {
        let mut ev = self.event(EventKind::StepIntegrated);
        ev.step = Some(index);
        ev.status = Some(status.to_owned());
        ev.message = Some(if status == "integrated" {
            short(message).to_owned()
        } else {
            message.to_owned()
        });
        self.publish(ev);
    }
}

/// The task's state when nothing can run any more: `waiting_quota` with the earliest
/// resume when every stop was quota, else the first other stop.
fn park_reason(stops: &[Stop]) -> Option<Stop> {
    let first = stops.first()?;
    if stops.iter().all(|s| s.status == TaskStatus::WaitingQuota) {
        let resume_at: Option<OffsetDateTime> = stops.iter().filter_map(|s| s.resume_at).min();
        return Some(Stop {
            status: TaskStatus::WaitingQuota,
            reason: first.reason.clone(),
            resume_at,
        });
    }
    stops
        .iter()
        .find(|s| s.status != TaskStatus::WaitingQuota)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::{overlaps, park_reason};
    use crate::engine::Stop;
    use openchef_core::TaskStatus;

    fn v(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn scopes_overlap_on_equal_paths_and_prefixes() {
        assert!(overlaps(&v(&["src/a.rs"]), &v(&["src/a.rs"])));
        assert!(overlaps(&v(&["src"]), &v(&["src/a.rs"])));
        assert!(overlaps(&v(&["src/a.rs"]), &v(&["./src/"])));
        assert!(!overlaps(&v(&["src/a.rs"]), &v(&["src/ab.rs"])));
        assert!(!overlaps(&v(&["src/a"]), &v(&["src/ab"])));
        assert!(!overlaps(&v(&["docs"]), &v(&["src"])));
        assert!(overlaps(&v(&[]), &v(&["src"])), "unscoped touches anything");
        assert!(
            overlaps(&v(&["."]), &v(&["src"])),
            "the root holds everything"
        );
    }

    #[test]
    fn park_waits_for_quota_only_when_every_stop_is_quota() {
        let at = |m| Some(time::OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(m));
        let quota = |m| Stop {
            status: TaskStatus::WaitingQuota,
            reason: format!("q{m}"),
            resume_at: at(m),
        };
        let p = park_reason(&[quota(9), quota(3)]).unwrap();
        assert_eq!((p.status, p.resume_at), (TaskStatus::WaitingQuota, at(3)));
        let failed = Stop {
            status: TaskStatus::NeedsAttention,
            reason: "broken".into(),
            resume_at: None,
        };
        let p = park_reason(&[quota(1), failed.clone()]).unwrap();
        assert_eq!(p, failed);
        assert!(park_reason(&[]).is_none());
    }
}
