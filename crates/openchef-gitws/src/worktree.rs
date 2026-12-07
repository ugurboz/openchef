//! Task worktrees outside the user's repository.

use std::path::{Path, PathBuf};

use crate::git::{Git, Repo, linked_git_dirs};
use crate::{CONTROL_DIR, DEFAULT_EXCLUDES, Error};

/// One task's (or team step's) linked worktree.
#[derive(Debug, Clone)]
pub struct Worktree {
    /// Where it is checked out.
    pub path: PathBuf,
    /// Its branch.
    pub branch: String,
    pub(crate) git: Git,
    /// Where OpenChef keeps this work tree's own files (failover patches): inside a
    /// task worktree, [`CONTROL_DIR`]; for a shadow-tracked folder, beside the shadow
    /// git directory, so nothing is written into the user's folder (D-049).
    pub(crate) control: PathBuf,
    /// The user's own folder, tracked by a shadow (D-049), rather than a checkout
    /// OpenChef owns: nothing may be reset or cleaned there wholesale.
    pub(crate) in_place: bool,
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

impl Repo {
    /// Creates `branch` at `base` and checks it out in a new linked worktree at `path`.
    /// Idempotent for recovery: if `path` already is a worktree of this repository on
    /// `branch`, it is returned as is.
    ///
    /// # Errors
    ///
    /// [`Error::WorktreeMismatch`] when `path` holds anything else; [`Error::Invalid`]
    /// for a relative path or an invalid branch name.
    pub async fn create_worktree(
        &self,
        path: &Path,
        branch: &str,
        base: &str,
    ) -> Result<Worktree, Error> {
        if !path.is_absolute() {
            return Err(Error::Invalid(format!(
                "worktree path {} is not absolute",
                path.display()
            )));
        }
        if let Err(e) = self
            .git
            .run(&self.root, None, &["check-ref-format", "--branch", branch])
            .await
        {
            return Err(Error::Invalid(format!(
                "invalid branch name {branch:?}: {e}"
            )));
        }
        match std::fs::metadata(path) {
            Ok(_) => return self.check_existing(path, branch).await,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(format!("stat {}", path.display()), e)),
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io("create worktree parent", e))?;
        }
        let path_arg = path.to_string_lossy();
        let base_arg = format!("{base}^{{commit}}");
        self.git
            .run(
                &self.root,
                None,
                &[
                    "worktree", "add", "--quiet", "-b", branch, &path_arg, &base_arg,
                ],
            )
            .await?;
        self.opened(path, branch)
    }

    /// The worktree at `path` on `branch`, its git pinned to the directories the
    /// repository records for it (the agent can rewrite its `.git` file).
    fn opened(&self, path: &Path, branch: &str) -> Result<Worktree, Error> {
        let Some(dirs) = linked_git_dirs(&self.root, path) else {
            return Err(Error::WorktreeMismatch {
                path: path.to_path_buf(),
                reason: format!(
                    "not a linked worktree of {} (no single admin directory names it)",
                    self.root.display()
                ),
            });
        };
        Ok(Worktree {
            path: path.to_path_buf(),
            branch: branch.to_owned(),
            git: self.git.pinned(&dirs, path),
            control: path.join(CONTROL_DIR),
            in_place: false,
        })
    }

    /// The existing worktree at `path`, if the repository records it and it is on
    /// `branch`.
    async fn check_existing(&self, path: &Path, branch: &str) -> Result<Worktree, Error> {
        let wt = self.opened(path, branch)?;
        let on = wt
            .git
            .line(&wt.path, &["symbolic-ref", "--short", "HEAD"])
            .await
            .map_err(|_| Error::WorktreeMismatch {
                path: wt.path.clone(),
                reason: "detached HEAD".into(),
            })?;
        if on != wt.branch {
            return Err(Error::WorktreeMismatch {
                path: wt.path.clone(),
                reason: format!("branch {on}"),
            });
        }
        Ok(wt)
    }

    /// Removes the worktree at `path` (forcefully: it holds only OpenChef's work) and
    /// prunes git's record of it; with `delete_branch`, the branch too. A path that no
    /// longer exists is not an error.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn remove_worktree(
        &self,
        path: &Path,
        branch: &str,
        delete_branch: bool,
    ) -> Result<(), Error> {
        match std::fs::metadata(path) {
            Ok(_) => {
                let p = path.to_string_lossy();
                self.git
                    .run(
                        &self.root,
                        None,
                        &["worktree", "remove", "--force", "--force", &p],
                    )
                    .await?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(format!("stat {}", path.display()), e)),
        }
        self.git
            .run(&self.root, None, &["worktree", "prune"])
            .await?;
        if delete_branch && !branch.is_empty() {
            match self
                .git
                .run(&self.root, None, &["branch", "-D", "--", branch])
                .await
            {
                Err(Error::Git { stderr, .. }) if stderr.contains("not found") => {}
                other => drop(other?),
            }
        }
        Ok(())
    }
}

impl Worktree {
    /// Where OpenChef's own files for this work tree go (failover patches).
    #[must_use]
    pub fn control_dir(&self) -> &Path {
        &self.control
    }

    /// Whether this is the user's own folder, tracked in place by a shadow (D-049):
    /// work there is never thrown away wholesale, only on the user's `undo`.
    #[must_use]
    pub const fn in_place(&self) -> bool {
        self.in_place
    }

    /// The worktree's current commit.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn head(&self) -> Result<String, Error> {
        self.git
            .line(&self.path, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await
    }

    /// Paths with uncommitted changes (modified, added, deleted, untracked; renames as
    /// both sides), excluding ignored files, [`CONTROL_DIR`] and untracked caches and
    /// build output (D-074). In a shadow-tracked folder a `.gitignore` counts even when
    /// it ignores itself (#105).
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn changed(&self) -> Result<Vec<String>, Error> {
        self.pin_ignore_files().await?;
        let out = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--no-renames",
                ],
            )
            .await?;
        let control = format!("{CONTROL_DIR}/");
        let entries: Vec<(bool, String)> = out
            .split(|b| *b == 0)
            .filter(|e| e.len() >= 4)
            .map(|e| {
                (
                    e.starts_with(b"??"),
                    String::from_utf8_lossy(&e[3..]).into_owned(),
                )
            })
            .filter(|(_, p)| p != CONTROL_DIR && !p.starts_with(&control))
            .collect();
        let skipped = self.untracked_output(&entries).await?;
        Ok(entries
            .into_iter()
            .filter(|(untracked, p)| !(*untracked && skipped.iter().any(|s| p.starts_with(s))))
            .map(|(_, p)| p)
            .collect())
    }

    /// The folders of untracked `entries` that [`DEFAULT_EXCLUDES`] names (caches,
    /// dependencies, build output) and the repository tracks nothing in, plus those
    /// files themselves (`.DS_Store`): a step commit leaves them out (#347). A folder
    /// with tracked files is the project's own, so new files there still commit.
    async fn untracked_output(&self, entries: &[(bool, String)]) -> Result<Vec<String>, Error> {
        let mut candidates: Vec<String> = entries
            .iter()
            .filter(|(untracked, _)| *untracked)
            .filter_map(|(_, p)| excluded_prefix(p))
            .collect();
        candidates.sort();
        candidates.dedup();
        if candidates.is_empty() {
            return Ok(candidates);
        }
        let mut args = vec!["ls-files", "-z", "--"];
        args.extend(candidates.iter().map(String::as_str));
        let tracked = self.git.run(&self.path, None, &args).await?;
        let tracked: Vec<String> = tracked
            .split(|b| *b == 0)
            .filter(|e| !e.is_empty())
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        Ok(candidates
            .into_iter()
            .filter(|c| !tracked.iter().any(|t| t.starts_with(c.as_str())))
            .collect())
    }

    /// Everything committed on the branch since `base` (`git diff base HEAD`), cut at
    /// `limit` bytes: the whole task for the integration audit (D-042).
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn diff_from(&self, base: &str, limit: usize) -> Result<String, Error> {
        let from = format!("{base}^{{commit}}");
        let out = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    &from,
                    "HEAD",
                    "--",
                ],
            )
            .await?;
        let mut text = String::from_utf8_lossy(&out).into_owned();
        if text.len() > limit {
            let mut cut = limit;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
        }
        Ok(text)
    }

    /// The step's uncommitted change for a reviewer: `git diff HEAD` of tracked files and
    /// the contents of untracked ones, cut at `limit` bytes. Read-only for the files: in a
    /// task worktree the index is not touched; in a shadow-tracked folder a hidden
    /// `.gitignore` is staged so it shows (#105), and a change to ignore rules starts the
    /// diff with a note that the files they hide are not shown.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn diff(&self, limit: usize) -> Result<String, Error> {
        self.pin_ignore_files().await?;
        let tracked = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "HEAD",
                    "--",
                ],
            )
            .await?;
        let mut out = String::new();
        if self.in_place && self.ignore_rules_changed().await? {
            out.push_str(IGNORE_NOTE);
        }
        out.push_str(&String::from_utf8_lossy(&tracked));
        let untracked = self
            .git
            .run(
                &self.path,
                None,
                &["ls-files", "--others", "--exclude-standard", "-z"],
            )
            .await?;
        let control = format!("{CONTROL_DIR}/");
        for raw in untracked.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            if out.len() >= limit {
                break;
            }
            let rel = String::from_utf8_lossy(raw).into_owned();
            if rel == CONTROL_DIR || rel.starts_with(&control) {
                continue;
            }
            let body = std::fs::read(self.path.join(&rel)).unwrap_or_default();
            let text = if body.contains(&0) {
                "(binary file)".to_owned()
            } else {
                String::from_utf8_lossy(&body).into_owned()
            };
            out.push_str("new file: ");
            out.push_str(&rel);
            out.push('\n');
            out.push_str(&text);
            out.push('\n');
        }
        if out.len() > limit {
            let mut cut = limit;
            while !out.is_char_boundary(cut) {
                cut -= 1;
            }
            out.truncate(cut);
        }
        Ok(out)
    }

    /// Whether a `.gitignore` is among the uncommitted changes (new ones included).
    async fn ignore_rules_changed(&self) -> Result<bool, Error> {
        let out = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--",
                    ":(glob)**/.gitignore",
                ],
            )
            .await?;
        Ok(out.iter().any(|b| *b != 0))
    }
}

/// Heads a shadow's diff when the step changed ignore rules (#105).
pub(crate) const IGNORE_NOTE: &str = "note: this change edits .gitignore; files the new rules hide are not shown here, and OpenChef neither reviews nor undoes them\n\n";

/// The leading part of `path` up to the first component [`DEFAULT_EXCLUDES`] names,
/// with its trailing `/` for a folder: `a/__pycache__/x.pyc` gives `a/__pycache__/`.
fn excluded_prefix(path: &str) -> Option<String> {
    let mut end = 0;
    for part in path.split('/') {
        end += part.len();
        let is_dir = end < path.len();
        let named = DEFAULT_EXCLUDES.iter().any(|x| match x.strip_suffix('/') {
            Some(dir) => is_dir && part == dir,
            None => part == *x,
        });
        if named {
            return Some(path[..end + usize::from(is_dir)].to_owned());
        }
        end += 1;
    }
    None
}
