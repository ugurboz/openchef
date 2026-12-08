//! Integration (§8.1 `team`, D-041): rebasing a step branch onto the integration branch,
//! fast-forwarding the integration branch, and `openchef merge` into the user's branch.

use crate::commit::{FALLBACK_IDENTITY, TRAILER_STEP, TRAILER_TASK};
use crate::git::Repo;
use crate::{Error, Worktree};

/// How a rebase went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rebased {
    /// The branch now sits on top of the target; its new head.
    Clean(String),
    /// It conflicted and was aborted: the branch is unchanged. The conflicting files.
    Conflict(Vec<String>),
}

/// One file a branch changed, from `git diff --numstat` (R7.O2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// The path, relative to the repository.
    pub path: String,
    /// Lines added; 0 for a binary file.
    pub added: u32,
    /// Lines removed; 0 for a binary file.
    pub removed: u32,
}

/// One commit of a squashed task (D-078): the task's work up to `through`, a commit on
/// its branch, described by `message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SquashCommit {
    /// The branch commit whose files this commit ends with.
    pub through: String,
    /// The whole commit message.
    pub message: String,
}

/// How `openchef merge` went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merged {
    /// The user's branch moved forward to this commit.
    FastForward(String),
    /// A merge commit was made.
    Merge(String),
    /// It conflicted and was aborted: nothing changed. The conflicting files.
    Conflict(Vec<String>),
    /// The branch changes no file: nothing was merged (a task that only looked).
    Nothing,
}

/// The unmerged paths of a stopped rebase or merge in `dir`.
async fn conflicts(git: &crate::git::Git, dir: &std::path::Path) -> Result<Vec<String>, Error> {
    let out = git
        .line(dir, &["diff", "--name-only", "--diff-filter=U"])
        .await?;
    Ok(out.lines().map(str::to_owned).collect())
}

impl Worktree {
    /// Rebases this worktree's branch onto `onto` (a branch or commit). A conflict is
    /// aborted, leaving the branch as it was, and reported with its files.
    ///
    /// # Errors
    ///
    /// Git failures other than a conflict.
    pub async fn rebase_onto(&self, onto: &str) -> Result<Rebased, Error> {
        let mut args: Vec<&str> = Vec::new();
        if !self.has_identity().await {
            args.extend(FALLBACK_IDENTITY);
        }
        args.extend(["rebase", "--quiet", "--no-autostash", onto]);
        match self.git.run(&self.path, None, &args).await {
            Ok(_) => Ok(Rebased::Clean(self.head().await?)),
            Err(Error::Git { stderr, args }) => {
                let files = conflicts(&self.git, &self.path).await.unwrap_or_default();
                // Abort whatever stopped, conflict or not, so the branch is untouched.
                let aborted = self.git.run(&self.path, None, &["rebase", "--abort"]).await;
                if files.is_empty() {
                    return Err(Error::Git { args, stderr });
                }
                aborted?;
                Ok(Rebased::Conflict(files))
            }
            Err(e) => Err(e),
        }
    }

    /// Fast-forwards this worktree's branch (checked out here) to `to`.
    ///
    /// # Errors
    ///
    /// When `to` does not descend from the branch, or git fails.
    pub async fn fast_forward(&self, to: &str) -> Result<String, Error> {
        self.git
            .run(&self.path, None, &["merge", "--ff-only", "--quiet", to])
            .await?;
        self.head().await
    }
}

impl Repo {
    /// The files changed from `base` to `branch`, with line counts, never their content.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown commit or branch.
    pub async fn changed_files(&self, base: &str, branch: &str) -> Result<Vec<FileChange>, Error> {
        let range = format!("{base}..{branch}");
        let out = self
            .git
            .line(&self.root, &["diff", "--numstat", "--no-renames", &range])
            .await?;
        Ok(out
            .lines()
            .filter_map(|l| {
                let mut parts = l.splitn(3, '\t');
                let (added, removed, path) = (parts.next()?, parts.next()?, parts.next()?);
                Some(FileChange {
                    path: path.to_owned(),
                    // `-` marks a binary file.
                    added: added.parse().unwrap_or(0),
                    removed: removed.parse().unwrap_or(0),
                })
            })
            .collect())
    }

    /// Brings `branch` into the user's current branch (`openchef merge`): a
    /// fast-forward when possible, else a merge commit; a conflict is aborted. A
    /// branch that changes no file since it left the current branch merges nothing:
    /// its commits only record steps. The one operation that writes the user's
    /// working tree (§8.2).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] on a detached HEAD or tracked changes; git failures.
    pub async fn merge_into_current(&self, branch: &str) -> Result<Merged, Error> {
        self.merge_rev(branch, None).await
    }

    /// [`Repo::merge_into_current`] for a commit made by [`Repo::squash`]: a merge
    /// commit, when one is needed, says `message` instead of naming a bare commit.
    ///
    /// # Errors
    ///
    /// As [`Repo::merge_into_current`].
    pub async fn merge_squashed(&self, commit: &str, message: &str) -> Result<Merged, Error> {
        self.merge_rev(commit, Some(message)).await
    }

    async fn merge_rev(&self, branch: &str, message: Option<&str>) -> Result<Merged, Error> {
        let current = self
            .git
            .line(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .map_err(|_| Error::Invalid("HEAD is detached; check out a branch first".into()))?;
        let since = format!("HEAD...{branch}");
        if self
            .git
            .line(&self.root, &["diff", "--name-only", "--no-renames", &since])
            .await?
            .is_empty()
        {
            return Ok(Merged::Nothing);
        }
        let dirty = self
            .git
            .line(
                &self.root,
                &["status", "--porcelain", "--untracked-files=no"],
            )
            .await?;
        if !dirty.is_empty() {
            return Err(Error::Invalid(format!(
                "{current} has uncommitted changes; commit or stash them first"
            )));
        }
        if self
            .git
            .run(&self.root, None, &["merge", "--ff-only", "--quiet", branch])
            .await
            .is_ok()
        {
            return Ok(Merged::FastForward(self.head().await?));
        }
        let mut args: Vec<&str> = Vec::new();
        let name = self.git.line(&self.root, &["config", "user.name"]).await;
        let email = self.git.line(&self.root, &["config", "user.email"]).await;
        if !matches!((name, email), (Ok(n), Ok(e)) if !n.is_empty() && !e.is_empty()) {
            args.extend(FALLBACK_IDENTITY);
        }
        args.extend(["merge", "--no-ff", "--quiet"]);
        match message {
            Some(m) => args.extend(["-m", m]),
            None => args.push("--no-edit"),
        }
        args.push(branch);
        match self.git.run(&self.root, None, &args).await {
            Ok(_) => Ok(Merged::Merge(self.head().await?)),
            Err(Error::Git { args, stderr }) => {
                let files = conflicts(&self.git, &self.root).await.unwrap_or_default();
                let aborted = self.git.run(&self.root, None, &["merge", "--abort"]).await;
                if files.is_empty() {
                    return Err(Error::Git { args, stderr });
                }
                aborted?;
                Ok(Merged::Conflict(files))
            }
            Err(e) => Err(e),
        }
    }

    /// Each step's newest commit on `branch` since `base` (a deferred turn's commit comes
    /// after the step's own), oldest step first, read from the trailers (§8.2).
    ///
    /// # Errors
    ///
    /// Git failures, an unknown `base` or `branch`.
    pub async fn step_commits(
        &self,
        base: &str,
        branch: &str,
        task: &str,
    ) -> Result<Vec<(u32, String)>, Error> {
        let format = format!(
            "--format=%H%x1f%(trailers:key={TRAILER_TASK},valueonly,separator=%x2C)%x1f%(trailers:key={TRAILER_STEP},valueonly,separator=%x2C)%x1e"
        );
        let range = format!("{base}..{branch}");
        let out = self
            .git
            .run(&self.root, None, &["log", &format, &range])
            .await?;
        let mut steps: Vec<(u32, String)> = Vec::new();
        // Newest first: the first commit seen for a step is its newest.
        for record in String::from_utf8_lossy(&out).split('\x1e') {
            if let [sha, t, n] = record.trim().split('\x1f').collect::<Vec<_>>().as_slice()
                && t.trim() == task
                && let Ok(step) = n.trim().parse::<u32>()
                && !steps.iter().any(|(s, _)| *s == step)
            {
                steps.push((step, (*sha).to_owned()));
            }
        }
        steps.sort_by_key(|(s, _)| *s);
        Ok(steps)
    }

    /// Rebuilds a task's work since `base` as `commits`, in order: each has the files
    /// of its `through` commit and the previous one as parent. A commit that would
    /// change nothing is left out. Returns the last commit (`base` when none was
    /// made); no ref points at it until it is merged.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown commit.
    pub async fn squash(&self, base: &str, commits: &[SquashCommit]) -> Result<String, Error> {
        let tree = |rev: &str| format!("{rev}^{{tree}}");
        let mut parent = base.to_owned();
        let mut parent_tree = self
            .git
            .line(&self.root, &["rev-parse", &tree(base)])
            .await?;
        let mut identity: Vec<&str> = Vec::new();
        let name = self.git.line(&self.root, &["config", "user.name"]).await;
        let email = self.git.line(&self.root, &["config", "user.email"]).await;
        if !matches!((name, email), (Ok(n), Ok(e)) if !n.is_empty() && !e.is_empty()) {
            identity.extend(FALLBACK_IDENTITY);
        }
        for c in commits {
            let files = self
                .git
                .line(&self.root, &["rev-parse", &tree(&c.through)])
                .await?;
            if files == parent_tree {
                continue;
            }
            let mut args = identity.clone();
            args.extend([
                "commit-tree",
                files.as_str(),
                "-p",
                parent.as_str(),
                "-F",
                "-",
            ]);
            let made = self
                .git
                .run(&self.root, Some(c.message.as_bytes()), &args)
                .await?;
            String::from_utf8_lossy(&made)
                .trim()
                .clone_into(&mut parent);
            parent_tree = files;
        }
        Ok(parent)
    }

    /// Whether the user's checkout holds a squashed commit of `task` made since `base`
    /// (its [`TRAILER_TASK`] trailer): the task was merged although its branch is not.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown `base`.
    pub async fn holds_task(&self, base: &str, task: &str) -> Result<bool, Error> {
        let grep = format!("--grep=^{TRAILER_TASK}: {task}$");
        let range = format!("{base}..HEAD");
        Ok(!self
            .git
            .line(&self.root, &["log", "-1", "--format=%H", &grep, &range])
            .await?
            .is_empty())
    }
}
