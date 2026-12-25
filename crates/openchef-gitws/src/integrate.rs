//! Integration (§8.1 `team`, D-041): rebasing a step branch onto the integration branch,
//! fast-forwarding the integration branch, and `openchef merge` into the user's branch.

use std::path::Path;

use crate::commit::{FALLBACK_IDENTITY, TRAILER_STEP, TRAILER_TAKEN_BACK, TRAILER_TASK};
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
        self.on_its_branch().await?;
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
        self.on_its_branch().await?;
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

    /// What changed from `base` to `branch` as a patch, cut at `limit` bytes.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown commit or branch.
    pub async fn diff_between(
        &self,
        base: &str,
        branch: &str,
        limit: usize,
    ) -> Result<String, Error> {
        let range = format!("{base}..{branch}");
        let args = [
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            &range,
            "--",
        ];
        let out = self.git.run(&self.root, None, &args).await?;
        Ok(crate::worktree::cut_text(&out, limit))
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

    /// [`Repo::merge_squashed`] into `onto`, the branch the task started on, whatever
    /// the user has checked out meanwhile: another branch than the open one moves
    /// without a file of the user's being touched.
    ///
    /// # Errors
    ///
    /// As [`Repo::merge_into_current`]; [`Error::Invalid`] when `onto` is open in
    /// another worktree, whose files would fall behind.
    pub async fn merge_onto(
        &self,
        onto: &str,
        commit: &str,
        message: &str,
    ) -> Result<Merged, Error> {
        if self.current_branch().await.as_deref() == Some(onto) {
            return self.merge_squashed(commit, message).await;
        }
        let full = format!("refs/heads/{onto}");
        let open = self
            .git
            .line(&self.root, &["worktree", "list", "--porcelain"])
            .await?;
        if open.lines().any(|l| l == format!("branch {full}")) {
            return Err(Error::Invalid(format!(
                "{onto} is checked out in another worktree; merge it there"
            )));
        }
        let tip = self
            .git
            .line(&self.root, &["rev-parse", "--verify", &full])
            .await?;
        if self.changed_between(&tip, commit).await?.is_empty() {
            return Ok(Merged::Nothing);
        }
        let ahead = ["merge-base", "--is-ancestor", &tip, commit];
        let merged = if self.git.run(&self.root, None, &ahead).await.is_ok() {
            Merged::FastForward(commit.to_owned())
        } else {
            let tree = match self
                .git
                .line(&self.root, &["merge-tree", "--write-tree", &tip, commit])
                .await
            {
                Ok(tree) => tree,
                // A conflict says nothing and exits with 1; anything else says why.
                Err(Error::Git { stderr, .. })
                    if stderr.starts_with("exit ") && stderr.ends_with(": 1") =>
                {
                    let theirs = self.changed_between(&tip, commit).await?;
                    let mut both = self.changed_between(commit, &tip).await?;
                    both.retain(|f| theirs.contains(f));
                    return Ok(Merged::Conflict(both));
                }
                Err(e) => {
                    return Err(Error::Invalid(format!(
                        "cannot merge into {onto} while another branch is open; \
                         `git switch {onto}`, then merge again ({e})"
                    )));
                }
            };
            let mut args = self.identity().await;
            args.extend(["commit-tree", &tree, "-p", &tip, "-p", commit, "-F", "-"]);
            let made = self
                .git
                .run(&self.root, Some(message.as_bytes()), &args)
                .await?;
            Merged::Merge(String::from_utf8_lossy(&made).trim().to_owned())
        };
        if let Merged::FastForward(new) | Merged::Merge(new) = &merged {
            // The old tip: a commit made meanwhile is never lost.
            self.git
                .run(&self.root, None, &["update-ref", &full, new, &tip])
                .await?;
        }
        Ok(merged)
    }

    /// The files `rev` changed since it left `from`.
    async fn changed_between(&self, from: &str, rev: &str) -> Result<Vec<String>, Error> {
        let since = format!("{from}...{rev}");
        let out = self
            .git
            .line(&self.root, &["diff", "--name-only", "--no-renames", &since])
            .await?;
        Ok(out.lines().map(str::to_owned).collect())
    }

    /// Which of `files` would land on a file of the user that git does not track. git
    /// itself keeps such a file only when no ignore rule hides it.
    async fn untracked_among(&self, files: &[String]) -> Result<Vec<String>, Error> {
        let tracked = self.git.run(&self.root, None, &["ls-files", "-z"]).await?;
        let tracked: std::collections::HashSet<&[u8]> = tracked.split(|b| *b == 0).collect();
        let mut there: Vec<&str> = files
            .iter()
            .filter(|f| !tracked.contains(f.as_bytes()))
            // The file itself, or a file where the task has a folder.
            .filter_map(|f| {
                Path::new(f).ancestors().find_map(|p| {
                    let on_disk = std::fs::symlink_metadata(self.root.join(p)).ok()?;
                    (p == Path::new(f) || !on_disk.is_dir()).then(|| p.to_str())?
                })
            })
            .collect();
        there.sort_unstable();
        there.dedup();
        let mut found = Vec::new();
        // A command line holds only so many names.
        for some in there.chunks(200) {
            let mut args = vec!["--literal-pathspecs", "ls-files", "--others", "-z", "--"];
            args.extend(some);
            let out = self.git.run(&self.root, None, &args).await?;
            found.extend(
                out.split(|b| *b == 0)
                    .filter(|f| !f.is_empty())
                    .map(|f| String::from_utf8_lossy(f).into_owned()),
            );
        }
        Ok(found)
    }

    /// The arguments that name a committer when the user's git names none.
    async fn identity(&self) -> Vec<&'static str> {
        let name = self.git.line(&self.root, &["config", "user.name"]).await;
        let email = self.git.line(&self.root, &["config", "user.email"]).await;
        if matches!((name, email), (Ok(n), Ok(e)) if !n.is_empty() && !e.is_empty()) {
            Vec::new()
        } else {
            FALLBACK_IDENTITY.to_vec()
        }
    }

    async fn merge_rev(&self, branch: &str, message: Option<&str>) -> Result<Merged, Error> {
        let current = self
            .git
            .line(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .map_err(|_| Error::Invalid("HEAD is detached; check out a branch first".into()))?;
        let changes = self.changed_between("HEAD", branch).await?;
        if changes.is_empty() {
            return Ok(Merged::Nothing);
        }
        // git merges over unstaged changes of other files, never over staged ones.
        let staged = self
            .git
            .line(&self.root, &["diff", "--cached", "--name-only"])
            .await?;
        if !staged.is_empty() {
            return Err(Error::Invalid(format!(
                "{current} has uncommitted changes that are staged; commit or stash them first"
            )));
        }
        let dirty = self
            .git
            .line(&self.root, &["diff", "--name-only", "--no-renames"])
            .await?;
        let dirty: Vec<&str> = dirty
            .lines()
            .filter(|f| changes.iter().any(|c| c == f))
            .collect();
        if !dirty.is_empty() {
            return Err(Error::Invalid(format!(
                "{current} has uncommitted changes in {}, which the task changed too; \
                 commit or stash them first",
                dirty.join(", ")
            )));
        }
        let hidden = self.untracked_among(&changes).await?;
        if !hidden.is_empty() {
            return Err(Error::Invalid(format!(
                "the task adds {}, which your project has already and git does not track, so \
                 the merge would write over it; move or rename it first",
                hidden.join(", ")
            )));
        }
        let git = self.git.unattended();
        if git
            .run(&self.root, None, &["merge", "--ff-only", "--quiet", branch])
            .await
            .is_ok()
        {
            return Ok(Merged::FastForward(self.head().await?));
        }
        let mut args: Vec<&str> = self.identity().await;
        args.extend(["merge", "--no-ff", "--quiet"]);
        match message {
            Some(m) => args.extend(["-m", m]),
            None => args.push("--no-edit"),
        }
        args.push(branch);
        match git.run(&self.root, None, &args).await {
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
        let identity: Vec<&str> = self.identity().await;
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

    /// Whether `at` (a branch, or `HEAD`) holds a squashed commit of `task` made since `base`
    /// (its [`TRAILER_TASK`] trailer) and `branch`, the task's own, has nothing newer: the
    /// task was merged although its branch is not. `false` again once it was taken back,
    /// or once a deferred turn added work after the merge.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown `base`.
    pub async fn holds_task(
        &self,
        at: &str,
        base: &str,
        task: &str,
        branch: &str,
    ) -> Result<bool, Error> {
        let commits = self.landed(at, base, task).await?;
        let Some(last) = commits.first() else {
            return Ok(false);
        };
        // A branch deleted after the merge has nothing newer.
        let Some(tip) = self.branch_head(branch).await else {
            return Ok(true);
        };
        let show = |format: &'static str, rev: String| async move {
            self.git
                .line(&self.root, &["show", "--no-patch", format, &rev])
                .await
        };
        // The squashed commit has the branch's files, unless the user rebased it; its
        // author date stays the time of the merge even then.
        if show("--format=%T", last.clone()).await? == show("--format=%T", tip.clone()).await? {
            return Ok(true);
        }
        let merged = show("--format=%at", last.clone()).await?;
        // Within the same second it is not known: not merged, which loses nothing.
        Ok(self.committed_at(&tip).await? < merged.parse().unwrap_or(0))
    }

    /// The newest commit of `task` that stands in `at` with the files of a commit of
    /// `branch`, the task's own: work added to the branch after that merge begins there.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown `base` or `branch`.
    pub async fn merged_up_to(
        &self,
        at: &str,
        base: &str,
        task: &str,
        branch: &str,
    ) -> Result<Option<String>, Error> {
        let Some(last) = self.landed(at, base, task).await?.into_iter().next() else {
            return Ok(None);
        };
        let tree = ["show", "--no-patch", "--format=%T", last.as_str()];
        let files = self.git.line(&self.root, &tree).await?;
        let range = format!("{base}..{branch}");
        let own = self
            .git
            .line(&self.root, &["log", "--format=%T", &range])
            .await?;
        Ok(own.lines().any(|t| t == files).then_some(last))
    }

    /// When `rev` was committed, in seconds since 1970.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown `rev`.
    pub async fn committed_at(&self, rev: &str) -> Result<i64, Error> {
        let at = self
            .git
            .line(&self.root, &["show", "--no-patch", "--format=%ct", rev])
            .await?;
        at.parse()
            .map_err(|_| Error::Invalid(format!("{rev} has no commit time: {at:?}")))
    }

    /// The commits of `task` that stand in `at` since `base`, newest first: those made
    /// after the last one that took it back.
    async fn landed(&self, at: &str, base: &str, task: &str) -> Result<Vec<String>, Error> {
        let made = format!("--grep=^{TRAILER_TASK}: {task}$");
        let back = format!("--grep=^{TRAILER_TAKEN_BACK}: {task}$");
        let format =
            format!("--format=%H %(trailers:key={TRAILER_TAKEN_BACK},valueonly,separator=%x2C)");
        let range = format!("{base}..{at}");
        let log = self
            .git
            .line(
                &self.root,
                &["log", "--date-order", &format, &made, &back, &range],
            )
            .await?;
        Ok(log
            .lines()
            .filter_map(|l| l.split_once(' ').or(Some((l, ""))))
            .take_while(|(_, back)| back.trim().is_empty())
            .map(|(commit, _)| commit.to_owned())
            .collect())
    }

    /// Takes `task`'s merged change out of `onto` again (`None`: the open branch), as
    /// `git revert` would (D-116): a commit on top of the task's own holds the files as
    /// they were before it and is merged like any other, so what came later stays, and a
    /// conflict or an uncommitted change of the user in the same files changes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the branch does not hold the task's change, or other
    /// commits stand between the task's own; as [`Repo::merge_onto`].
    pub async fn take_back(
        &self,
        onto: Option<&str>,
        base: &str,
        task: &str,
        title: &str,
    ) -> Result<Merged, Error> {
        let at = onto.map_or_else(|| "HEAD".to_owned(), |b| format!("refs/heads/{b}"));
        let name = onto.unwrap_or("the open branch");
        let commits = self.landed(&at, base, task).await?;
        let (Some(last), Some(first)) = (commits.first(), commits.last()) else {
            return Err(Error::Invalid(format!(
                "{name} does not hold task {task}'s change"
            )));
        };
        let before = format!("{first}^");
        // With another commit between them, the files before the task lack that one too.
        let range = format!("{before}..{last}");
        let between = self
            .git
            .line(&self.root, &["rev-list", "--count", &range])
            .await?;
        if between != commits.len().to_string() {
            return Err(Error::Invalid(format!(
                "other commits stand between those of task {task} on {name}"
            )));
        }
        let files = self
            .git
            .line(&self.root, &["rev-parse", &format!("{before}^{{tree}}")])
            .await?;
        let subject = format!("Take back: {title}");
        let message = format!("{subject}\n\n{TRAILER_TAKEN_BACK}: {task}\n");
        let mut args = self.identity().await;
        args.extend(["commit-tree", &files, "-p", last, "-F", "-"]);
        let made = self
            .git
            .run(&self.root, Some(message.as_bytes()), &args)
            .await?;
        let made = String::from_utf8_lossy(&made).trim().to_owned();
        match onto {
            Some(b) => self.merge_onto(b, &made, &subject).await,
            None => self.merge_squashed(&made, &subject).await,
        }
    }

    /// Commits exactly `files` (paths from the repository's root, untracked and deleted
    /// ones too) as they are in the user's checkout, on the branch that is open (D-127).
    /// Every other change, staged or not, stays as it is, and no hook runs.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] without files, on a detached `HEAD`, or when a file has
    /// nothing to commit; git failures (a merge under way, an ignored file).
    pub async fn commit_files(&self, files: &[String], message: &str) -> Result<String, Error> {
        if files.is_empty() {
            return Err(Error::Invalid("name the files to commit".into()));
        }
        // `HEAD` names no branch: the commit would be lost on the next switch.
        self.git
            .line(&self.root, &["symbolic-ref", "--quiet", "HEAD"])
            .await
            .map_err(|_| Error::Invalid("HEAD is detached; check out a branch first".into()))?;
        for f in files {
            // A path is a file's name, never a pattern that takes in more.
            let args = ["--literal-pathspecs", "status", "--porcelain", "--", f];
            if self.git.line(&self.root, &args).await?.is_empty() {
                return Err(Error::Invalid(format!("{f} has no change to commit")));
            }
        }
        let names = files.iter().map(String::as_str);
        // Makes new files known, without their content, so `--only` takes them.
        let mut add = vec!["--literal-pathspecs", "add", "--intent-to-add", "--"];
        add.extend(names.clone());
        self.git.run(&self.root, None, &add).await?;
        let mut args = self.identity().await;
        args.extend(["--literal-pathspecs", "commit", "--quiet", "--only"]);
        args.extend(["--file=-", "--"]);
        args.extend(names);
        self.git
            .unattended()
            .run(&self.root, Some(message.as_bytes()), &args)
            .await?;
        self.head().await
    }

    /// The project's hooks git would run on a commit or a merge. OpenChef runs none
    /// of them (they run arbitrary shell), so the user hears which were skipped.
    /// Follows `core.hooksPath` (husky and the like); a hook git would not run (not
    /// executable, a `.sample`) does not count. Empty when git cannot say.
    pub async fn commit_hooks(&self) -> Vec<String> {
        let Ok(dir) = self
            .git
            .line(
                &self.root,
                &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
            )
            .await
        else {
            return Vec::new();
        };
        let dir = std::path::Path::new(&dir);
        COMMIT_HOOKS
            .iter()
            .filter(|h| runnable(&dir.join(h)))
            .map(|h| (*h).to_owned())
            .collect()
    }
}

/// Hooks a commit or a merge in the user's checkout would run.
const COMMIT_HOOKS: [&str; 6] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-merge-commit",
    "post-merge",
];

/// Whether git would run the hook file at `path`.
fn runnable(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}
