//! Task worktrees outside the user's repository.

use std::path::{Path, PathBuf};

use crate::git::{Git, Repo, linked_git_dirs};
use crate::{CONTROL_DIR, Error};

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
            Ok(_) => return self.open_worktree(path, branch).await,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(Error::io(format!("stat {}", path.display()), e)),
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::io("create worktree parent", e))?;
        }
        let path_arg = path.to_string_lossy();
        let base_arg = format!("{base}^{{commit}}");
        self.git
            .unattended()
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
    ///
    /// # Errors
    ///
    /// [`Error::WorktreeMismatch`] when `path` holds anything else.
    pub async fn open_worktree(&self, path: &Path, branch: &str) -> Result<Worktree, Error> {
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

    /// Points `HEAD` back at the task's branch. The agent can write a task worktree's own
    /// `HEAD`: pointed at the user's branch, the next commit or reset would move that one,
    /// and pointed at a commit of its own, a review would not see its work.
    pub(crate) async fn on_its_branch(&self) -> Result<(), Error> {
        if self.in_place {
            return Ok(());
        }
        let want = format!("refs/heads/{}", self.branch);
        let now = self
            .git
            .line(&self.path, &["symbolic-ref", "--quiet", "HEAD"])
            .await;
        // An error is an answer here: a detached or broken HEAD.
        if now.is_ok_and(|now| now == want) {
            return Ok(());
        }
        self.git
            .run(&self.path, None, &["symbolic-ref", "HEAD", &want])
            .await
            .map(drop)
    }

    /// Whether any file differs between `base` and `HEAD`: step commits are made even
    /// for a step that changed nothing, so the commit count does not say.
    ///
    /// # Errors
    ///
    /// Git failures, an unknown `base`.
    pub async fn changed_since(&self, base: &str) -> Result<bool, Error> {
        let range = format!("{base}..HEAD");
        Ok(!self
            .git
            .line(&self.path, &["diff", "--name-only", "--no-renames", &range])
            .await?
            .is_empty())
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

    /// When the worktree's current commit was made, in seconds since the epoch.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn committed_at(&self) -> Result<i64, Error> {
        let at = self
            .git
            .line(&self.path, &["show", "--no-patch", "--format=%ct", "HEAD"])
            .await?;
        at.parse()
            .map_err(|_| Error::Invalid(format!("HEAD has no commit time: {at:?}")))
    }

    /// Paths with uncommitted changes (modified, added, deleted, untracked; renames as
    /// both sides), excluding ignored files and [`CONTROL_DIR`]. In a shadow-tracked
    /// folder a `.gitignore` counts even when it ignores itself (#105).
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn changed(&self) -> Result<Vec<String>, Error> {
        Ok(self
            .changed_paths()
            .await?
            .iter()
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect())
    }

    /// [`Self::changed`] minus new build output the repository does not ignore (#347,
    /// D-074): what a step commit takes. A tracked file is always taken.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn changed_for_commit(&self) -> Result<Vec<String>, Error> {
        Ok(self
            .paths_for_commit()
            .await?
            .iter()
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect())
    }

    /// The new git repositories inside the worktree: git cannot commit their files.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn repositories_inside(&self) -> Result<Vec<String>, Error> {
        let mut changed = self.changed().await?;
        changed.retain(|p| p.ends_with('/'));
        Ok(changed)
    }

    /// [`Self::changed`] as git's own bytes: a name need not be UTF-8.
    pub(crate) async fn changed_paths(&self) -> Result<Vec<Vec<u8>>, Error> {
        let entries = self.status_entries().await?;
        Ok(entries.into_iter().map(|(_, p)| p).collect())
    }

    /// [`Self::changed_for_commit`] as git's own bytes.
    pub(crate) async fn paths_for_commit(&self) -> Result<Vec<Vec<u8>>, Error> {
        Ok(self
            .status_entries()
            .await?
            .into_iter()
            .filter(|(untracked, p)| !(*untracked && is_build_output(&String::from_utf8_lossy(p))))
            .map(|(_, p)| p)
            .collect())
    }

    /// `(untracked, path)` of every uncommitted change, as [`Self::changed`] lists them.
    async fn status_entries(&self) -> Result<Vec<(bool, Vec<u8>)>, Error> {
        self.on_its_branch().await?;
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
        Ok(out
            .split(|b| *b == 0)
            .filter(|e| e.len() >= 4)
            .map(|e| (e.starts_with(b"??"), e[3..].to_vec()))
            .filter(|(_, p)| p != CONTROL_DIR.as_bytes() && !p.starts_with(control.as_bytes()))
            // A repository inside the user's own folder is not the shadow's to track.
            .filter(|(_, p)| !(self.in_place && p.ends_with(b"/")))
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
        Ok(cut_text(&out, limit))
    }

    /// The step's uncommitted change for a reviewer: `git diff HEAD` of tracked files and
    /// the contents of untracked ones a step commit takes (D-074), cut at `limit` bytes. Read-only for the files: in a
    /// task worktree the index is not touched; in a shadow-tracked folder a hidden
    /// `.gitignore` is staged so it shows (#105), and a change to ignore rules starts the
    /// diff with a note that the files they hide are not shown.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn diff(&self, limit: usize) -> Result<String, Error> {
        self.on_its_branch().await?;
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
            if rel == CONTROL_DIR || rel.starts_with(&control) || is_build_output(&rel) {
                continue;
            }
            let text = shown(&self.path.join(&rel), limit - out.len());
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

    /// The folders of dependencies, caches and build output here: named as such and
    /// ignored whole by git, so a build makes them again. `git clean` with these names
    /// takes other ignored folders too.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn build_output(&self) -> Result<Vec<PathBuf>, Error> {
        let out = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--ignored=matching",
                    "--untracked-files=all",
                ],
            )
            .await?;
        Ok(out
            .split(|b| *b == 0)
            .filter_map(|entry| std::str::from_utf8(entry).ok()?.strip_prefix("!! "))
            .filter(|dir| {
                let name = dir.trim_end_matches('/').rsplit('/').next().unwrap_or(dir);
                dir.ends_with('/')
                    && crate::shadow::DEFAULT_EXCLUDES
                        .iter()
                        .any(|e| e.strip_suffix('/') == Some(name))
                    && name != ".git"
                    && name != CONTROL_DIR
            })
            .map(|dir| dir.trim_end_matches('/').split('/').collect::<PathBuf>())
            .map(|dir| self.path.join(dir))
            .collect())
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

/// What a review sees of the new file `p`, at most a little over `limit` bytes. It is read
/// outside the agent's sandbox, so a link is named and never followed, and nothing but a
/// regular file is opened (a pipe would never end).
fn shown(p: &Path, limit: usize) -> String {
    use std::io::Read as _;
    let kind = match std::fs::symlink_metadata(p) {
        Ok(m) => m.file_type(),
        Err(e) => return format!("(not readable: {e})"),
    };
    if kind.is_symlink() {
        return std::fs::read_link(p).map_or_else(
            |e| format!("(not readable: {e})"),
            |to| format!("(a link to {})", to.display()),
        );
    }
    if !kind.is_file() {
        return "(not a regular file)".to_owned();
    }
    let mut body = Vec::new();
    let most = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    match std::fs::File::open(p).and_then(|f| f.take(most).read_to_end(&mut body)) {
        Ok(_) if body.contains(&0) => "(binary file)".to_owned(),
        Ok(_) => String::from_utf8_lossy(&body).into_owned(),
        Err(e) => format!("(not readable: {e})"),
    }
}

/// Heads a shadow's diff when the step changed ignore rules (#105).
pub(crate) const IGNORE_NOTE: &str = "note: this change edits .gitignore; files the new rules hide are not shown here, and OpenChef neither reviews nor undoes them\n\n";

/// Directories that only hold generated files, and file names and extensions that are
/// build output in every project (D-074). Kept narrow: `build/`, `dist/` or `target/`
/// may hold sources, so they are left to the repository's own `.gitignore`.
const BUILD_DIRS: &[&str] = &[
    "__pycache__",
    "node_modules",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
];
const BUILD_FILES: &[&str] = &[".DS_Store", "Thumbs.db"];
const BUILD_EXTENSIONS: &[&str] = &["pyc", "pyo"];

/// Whether `path` (relative, `/`-separated as git prints it) is build output (D-074).
pub(crate) fn is_build_output(path: &str) -> bool {
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let last = parts.peek().is_none();
        if !last && BUILD_DIRS.contains(&part) {
            return true;
        }
        if last {
            return BUILD_FILES.contains(&part)
                || part
                    .rsplit_once('.')
                    .is_some_and(|(_, ext)| BUILD_EXTENSIONS.contains(&ext));
        }
    }
    false
}

/// Git's output as text of at most `limit` bytes, cut between characters.
pub(crate) fn cut_text(out: &[u8], limit: usize) -> String {
    let mut text = String::from_utf8_lossy(out).into_owned();
    if text.len() > limit {
        let mut cut = limit;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}
