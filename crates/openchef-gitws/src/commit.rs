//! Step commits with OpenChef trailers (§8.2), patch capture and reset on failover.

use std::path::Path;

use crate::worktree::Worktree;
use crate::{CONTROL_DIR, Error};

/// The task id trailer.
pub const TRAILER_TASK: &str = "OpenChef-Task";
/// The task whose change a commit takes back (D-116).
pub const TRAILER_TAKEN_BACK: &str = "OpenChef-Taken-Back";
/// The step number trailer.
pub const TRAILER_STEP: &str = "OpenChef-Step";
/// The agent trailer.
pub const TRAILER_AGENT: &str = "OpenChef-Agent";
/// The pool trailer.
pub const TRAILER_POOL: &str = "OpenChef-Pool";
/// The trailer of a deferred turn's commit: the approved request (R7.2).
pub const TRAILER_DEFERRED: &str = "Deferred-Approval";

/// Used only when the user has no git identity configured.
pub(crate) const FALLBACK_IDENTITY: [&str; 4] = [
    "-c",
    "user.name=OpenChef",
    "-c",
    "user.email=openchef@localhost",
];

/// The commit that records a verified step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepCommit {
    /// The task id.
    pub task: String,
    /// The step number, from 1.
    pub step: u32,
    /// The agent that did the work.
    pub agent: String,
    /// Its pool.
    pub pool: String,
    /// The first line of the message, e.g. the step title.
    pub subject: String,
}

impl StepCommit {
    fn message(&self) -> Result<String, Error> {
        if self.task.is_empty() || self.step < 1 || self.agent.is_empty() || self.pool.is_empty() {
            return Err(Error::Invalid(format!(
                "step commit needs task, step, agent and pool: {self:?}"
            )));
        }
        let first = self.subject.lines().next().unwrap_or("").trim();
        let subject = if first.is_empty() {
            format!("OpenChef step {}", self.step)
        } else {
            first.to_owned()
        };
        Ok(format!(
            "{subject}\n\n{TRAILER_TASK}: {}\n{TRAILER_STEP}: {}\n{TRAILER_AGENT}: {}\n{TRAILER_POOL}: {}\n",
            self.task, self.step, self.agent, self.pool
        ))
    }
}

impl Worktree {
    /// Commits the agent's changes ([`Worktree::changed`], so never [`CONTROL_DIR`] or
    /// ignored files) as the record of a verified step and returns the commit.
    /// Idempotent: if the branch already has a commit for this task and step since
    /// `base` (a replay after a crash), that commit is returned. A step without changes
    /// still gets an empty commit, so every verified step is in history. Hooks do not
    /// run.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an incomplete [`StepCommit`]; git failures.
    pub async fn commit_step(&self, base: &str, c: &StepCommit) -> Result<String, Error> {
        let message = c.message()?;
        self.on_its_branch().await?;
        if let Some(sha) = self.find_step_commit(base, &c.task, c.step).await? {
            return Ok(sha);
        }
        self.commit_all(&message).await
    }

    /// Commits the work of a deferred turn the user approved (R7.2, D-052) after the
    /// step's verification passed again: [`Worktree::commit_step`]'s commit with the
    /// trailer [`TRAILER_DEFERRED`] naming the approved request. Idempotent on that
    /// trailer since `base`, so a replay after a crash finds the commit it made.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for an incomplete [`StepCommit`]; git failures.
    pub async fn commit_deferred(
        &self,
        base: &str,
        c: &StepCommit,
        approval: i64,
    ) -> Result<String, Error> {
        let message = format!("{}{TRAILER_DEFERRED}: {approval}\n", c.message()?);
        self.on_its_branch().await?;
        if let Some(sha) = self.find_deferred_commit(base, approval).await? {
            return Ok(sha);
        }
        self.commit_all(&message).await
    }

    /// The commit of the deferred turn of request `approval` since `base`, if any.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn find_deferred_commit(
        &self,
        base: &str,
        approval: i64,
    ) -> Result<Option<String>, Error> {
        let format = format!(
            "--format=%H%x1f%(trailers:key={TRAILER_DEFERRED},valueonly,separator=%x2C)%x1e"
        );
        let range = format!("{base}..HEAD");
        let out = self
            .git
            .run(&self.path, None, &["log", &format, &range])
            .await?;
        let want = approval.to_string();
        let text = String::from_utf8_lossy(&out);
        Ok(text.split('\x1e').find_map(|record| {
            match record.trim().split('\x1f').collect::<Vec<_>>().as_slice() {
                [sha, id] if id.trim() == want => Some((*sha).to_owned()),
                _ => None,
            }
        }))
    }

    /// Stages every change ([`Worktree::changed`]) and commits it with `message`, even
    /// when nothing changed; hooks do not run. Returns the new commit.
    async fn commit_all(&self, message: &str) -> Result<String, Error> {
        self.stage(&self.paths_for_commit().await?).await?;
        let mut args: Vec<&str> = Vec::new();
        if !self.has_identity().await {
            args.extend(FALLBACK_IDENTITY);
        }
        args.extend([
            "commit",
            "--quiet",
            "--no-verify",
            "--allow-empty",
            "--cleanup=verbatim",
            "--file=-",
        ]);
        self.git
            .run(&self.path, Some(message.as_bytes()), &args)
            .await?;
        self.head().await
    }

    /// Stages exactly `paths`, as [`Worktree::changed`] lists them. Never `add -- .` with
    /// [`CONTROL_DIR`] excluded by name: git refuses that when the directory is ignored. A
    /// repository inside is left out: git would record it as a link to nowhere. One git
    /// already tracks is staged by `update-index`, as `add` would look into it.
    pub(crate) async fn stage(&self, paths: &[Vec<u8>]) -> Result<(), Error> {
        let (repositories, files): (Vec<&[u8]>, Vec<&[u8]>) = paths
            .iter()
            .map(Vec::as_slice)
            .filter(|p| !p.ends_with(b"/"))
            .partition(|p| {
                std::fs::symlink_metadata(self.path.join(crate::shadow::relative(p)))
                    .is_ok_and(|m| m.is_dir())
            });
        if !repositories.is_empty() {
            let mut spec = repositories.join(&0);
            spec.push(0);
            self.git
                .run(
                    &self.path,
                    Some(&spec),
                    &["update-index", "--remove", "-z", "--stdin"],
                )
                .await?;
        }
        if files.is_empty() {
            return Ok(());
        }
        let mut spec = files.join(&0);
        spec.push(0);
        self.git
            .run(
                &self.path,
                Some(&spec),
                // --force: a tracked file under a folder ignored later (#520) is
                // refused otherwise; status never lists ignored untracked files, so
                // nothing ignored and new gets in.
                &[
                    "add",
                    "--all",
                    "--force",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn has_identity(&self) -> bool {
        let name = self.git.line(&self.path, &["config", "user.name"]).await;
        let email = self.git.line(&self.path, &["config", "user.email"]).await;
        matches!((name, email), (Ok(n), Ok(e)) if !n.is_empty() && !e.is_empty())
    }

    /// The commit recording `task`'s `step` on the branch since `base`, if any.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn find_step_commit(
        &self,
        base: &str,
        task: &str,
        step: u32,
    ) -> Result<Option<String>, Error> {
        let format = format!(
            "--format=%H%x1f%(trailers:key={TRAILER_TASK},valueonly,separator=%x2C)%x1f%(trailers:key={TRAILER_STEP},valueonly,separator=%x2C)%x1e"
        );
        let range = format!("{base}..HEAD");
        let out = self
            .git
            .run(&self.path, None, &["log", &format, &range])
            .await?;
        let want = step.to_string();
        let text = String::from_utf8_lossy(&out);
        for record in text.split('\x1e') {
            let fields: Vec<&str> = record.trim().split('\x1f').collect();
            if let [sha, t, s] = fields.as_slice()
                && t.trim() == task
                && s.trim() == want
            {
                return Ok(Some((*sha).to_owned()));
            }
        }
        Ok(None)
    }

    /// Saves every uncommitted change (staged, unstaged, untracked; binary included;
    /// [`CONTROL_DIR`] excluded) to `file`, by convention
    /// `.openchef/patches/step-N-<agent>.patch`. Returns whether there was anything to
    /// save; no file is written otherwise. The index is left as HEAD's.
    ///
    /// # Errors
    ///
    /// Git or file system failures.
    pub async fn capture_patch(&self, file: &Path) -> Result<bool, Error> {
        self.stage(&self.changed_paths().await?).await?;
        let patch = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "diff",
                    "--cached",
                    "--binary",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                ],
            )
            .await;
        let reset = self.git.run(&self.path, None, &["reset", "--quiet"]).await;
        let patch = patch?;
        reset?;
        if patch.is_empty() {
            return Ok(false);
        }
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io("create patch directory", e))?;
        }
        std::fs::write(file, patch)
            .map_err(|e| Error::io(format!("write patch {}", file.display()), e))?;
        Ok(true)
    }

    /// Puts back what [`Self::capture_patch`] saved in `file`, uncommitted: all of it, or,
    /// where it does not apply any more, nothing (`false`).
    ///
    /// # Errors
    ///
    /// When git cannot be run or `file` cannot be read.
    pub async fn apply_patch(&self, file: &Path) -> Result<bool, Error> {
        let patch = std::fs::read(file)
            .map_err(|e| Error::io(format!("read patch {}", file.display()), e))?;
        match self
            .git
            .run(&self.path, Some(&patch), &["apply", "--binary", "-"])
            .await
        {
            Ok(_) => Ok(true),
            Err(Error::Git { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Saves the change made by the branch's last commit (`HEAD^..HEAD`, binary
    /// included) to `file`: a team step's commit before the queue sends it back (D-041).
    /// Returns whether there was anything to save; no file is written otherwise.
    ///
    /// # Errors
    ///
    /// Git or file system failures.
    pub async fn save_head_patch(&self, file: &Path) -> Result<bool, Error> {
        let patch = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "diff",
                    "--binary",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "HEAD^",
                    "HEAD",
                ],
            )
            .await?;
        if patch.is_empty() {
            return Ok(false);
        }
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io("create patch directory", e))?;
        }
        std::fs::write(file, patch)
            .map_err(|e| Error::io(format!("write patch {}", file.display()), e))?;
        Ok(true)
    }

    /// The worktree's content as a git tree id: every uncommitted change (staged,
    /// unstaged, untracked; [`CONTROL_DIR`] excluded) on top of HEAD. Equal ids mean equal
    /// content, so a loop can tell when work returns to an earlier state. The index is
    /// left as HEAD's, as by [`Self::capture_patch`].
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn state(&self) -> Result<String, Error> {
        self.stage(&self.changed_paths().await?).await?;
        let tree = self.git.line(&self.path, &["write-tree"]).await;
        let reset = self.git.run(&self.path, None, &["reset", "--quiet"]).await;
        let tree = tree?;
        reset?;
        Ok(tree)
    }

    /// Discards every uncommitted change and moves the branch to `commit` (the last
    /// verified step), keeping [`CONTROL_DIR`].
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] on the user's own folder (D-049): there a reset would also
    /// revert the user's changes with no copy kept, so it is refused; undo takes a
    /// snapshot and then restores. When git fails.
    pub async fn reset_to(&self, commit: &str) -> Result<(), Error> {
        if self.in_place {
            return Err(Error::Invalid(format!(
                "{} is the user's own folder: a reset there would lose changes, take a snapshot and restore instead",
                self.path.display()
            )));
        }
        self.on_its_branch().await?;
        let target = format!("{commit}^{{commit}}");
        self.git
            .run(&self.path, None, &["reset", "--hard", "--quiet", &target])
            .await?;
        let exclude = format!("--exclude=/{CONTROL_DIR}/");
        self.git
            .run(
                &self.path,
                None,
                &["clean", "-d", "--force", "--quiet", &exclude],
            )
            .await?;
        Ok(())
    }
}
