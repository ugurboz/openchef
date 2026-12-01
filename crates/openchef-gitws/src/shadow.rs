//! Shadow tracking (D-049): a folder that is not a git repository, tracked by a private
//! git directory whose work tree is the folder itself. Agents work in place; OpenChef
//! commits, diffs, captures patches and resets through the shadow, exactly as in a task
//! worktree, and writes nothing into the folder.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::commit::FALLBACK_IDENTITY;
use crate::git::Git;
use crate::{Error, Worktree};

/// Never tracked: other repositories, dependencies, caches and build output.
pub const DEFAULT_EXCLUDES: &[&str] = &[
    ".git/",
    ".openchef/",
    "node_modules/",
    "target/",
    ".venv/",
    "venv/",
    "__pycache__/",
    ".DS_Store",
    "Thumbs.db",
    ".cache/",
    ".gradle/",
    "build/",
    "dist/",
    ".next/",
    "Pods/",
    "DerivedData/",
];

/// More files than this to track: the folder is too big for shadow tracking.
pub const MAX_FILES: usize = 20_000;
/// More bytes than this to track: the folder is too big for shadow tracking.
pub const MAX_BYTES: u64 = 1 << 30;

/// What tracking a folder found.
#[derive(Debug)]
pub enum Tracked {
    /// The folder is tracked; work in it through this worktree.
    Shadow(Worktree),
    /// Too big (or a root like the home directory) to track: work in place untracked.
    TooLarge {
        /// Why, for the user.
        reason: String,
    },
}

/// The git environment that points at `git_dir` with `folder` as the work tree.
fn shadow_git(base: &[(OsString, OsString)], git_dir: &Path, folder: &Path) -> Git {
    let mut env = base.to_vec();
    env.push((OsString::from("GIT_DIR"), git_dir.as_os_str().to_owned()));
    env.push((
        OsString::from("GIT_WORK_TREE"),
        folder.as_os_str().to_owned(),
    ));
    Git::from_env(env)
}

fn worktree(
    base: &[(OsString, OsString)],
    folder: &Path,
    git_dir: &Path,
    branch: &str,
) -> Worktree {
    Worktree {
        path: folder.to_path_buf(),
        branch: branch.to_owned(),
        git: shadow_git(base, git_dir, folder),
        control: control_dir(git_dir),
    }
}

/// Where a shadow's control files live: beside its git directory.
fn control_dir(git_dir: &Path) -> PathBuf {
    let mut name = git_dir.as_os_str().to_owned();
    name.push(".control");
    PathBuf::from(name)
}

/// Whether `folder` is a root nobody should track whole: `/` or the user's home.
fn is_root(folder: &Path, home: Option<&Path>) -> bool {
    folder.parent().is_none() || home.is_some_and(|h| crate::worktree::same_path(folder, h))
}

/// Starts tracking `folder` with a shadow git directory at `git_dir` on `branch`, with a
/// baseline commit of everything trackable. Idempotent for recovery: an existing shadow
/// is reopened as it is. `home` is the user's home directory, never tracked whole.
///
/// # Errors
///
/// [`Error::Invalid`] for relative paths; git and file system failures.
pub async fn track_folder(
    folder: &Path,
    git_dir: &Path,
    branch: &str,
    home: Option<&Path>,
) -> Result<Tracked, Error> {
    let base = crate::git::git_env(std::env::vars_os());
    track_with(&base, folder, git_dir, branch, home).await
}

/// [`track_folder`] with a given git environment (tests isolate git's configuration).
pub(crate) async fn track_with(
    base: &[(OsString, OsString)],
    folder: &Path,
    git_dir: &Path,
    branch: &str,
    home: Option<&Path>,
) -> Result<Tracked, Error> {
    if !folder.is_absolute() || !git_dir.is_absolute() {
        return Err(Error::Invalid(
            "a shadow needs absolute folder and git directory paths".into(),
        ));
    }
    if git_dir.join("HEAD").exists() {
        return Ok(Tracked::Shadow(worktree(base, folder, git_dir, branch)));
    }
    if is_root(folder, home) {
        return Ok(Tracked::TooLarge {
            reason: format!(
                "{} is a whole home or root folder; work there is not tracked",
                folder.display()
            ),
        });
    }
    std::fs::create_dir_all(git_dir)
        .map_err(|e| Error::io(format!("create {}", git_dir.display()), e))?;
    let wt = worktree(base, folder, git_dir, branch);
    let started = init(&wt, git_dir, branch).await;
    let outcome = match started {
        Ok(None) => baseline(&wt).await.map(|()| Tracked::Shadow(wt)),
        Ok(Some(reason)) => Ok(Tracked::TooLarge { reason }),
        Err(e) => Err(e),
    };
    if !matches!(outcome, Ok(Tracked::Shadow(_))) {
        // Nothing half-made stays behind: a later start tries again from scratch.
        let removed = std::fs::remove_dir_all(git_dir);
        drop(removed);
    }
    outcome
}

/// Creates the shadow repository and its excludes; `Some(reason)` when the folder is
/// too big to track.
async fn init(wt: &Worktree, git_dir: &Path, branch: &str) -> Result<Option<String>, Error> {
    wt.git.run(&wt.path, None, &["init", "--quiet"]).await?;
    let head = format!("refs/heads/{branch}");
    wt.git
        .run(&wt.path, None, &["symbolic-ref", "HEAD", &head])
        .await?;
    let info = git_dir.join("info");
    std::fs::create_dir_all(&info)
        .map_err(|e| Error::io(format!("create {}", info.display()), e))?;
    let excludes = DEFAULT_EXCLUDES.join("\n") + "\n";
    std::fs::write(info.join("exclude"), excludes)
        .map_err(|e| Error::io("write the shadow's excludes", e))?;
    let out = wt
        .git
        .run(
            &wt.path,
            None,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        )
        .await?;
    let files: Vec<&[u8]> = out.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
    if files.len() > MAX_FILES {
        return Ok(Some(format!(
            "{} has more than {MAX_FILES} files to track; work there is not tracked",
            wt.path.display()
        )));
    }
    let bytes: u64 = files
        .iter()
        .filter_map(|f| {
            std::fs::symlink_metadata(wt.path.join(String::from_utf8_lossy(f).as_ref())).ok()
        })
        .map(|m| m.len())
        .sum();
    if bytes > MAX_BYTES {
        return Ok(Some(format!(
            "{} holds more than 1 GiB to track; work there is not tracked",
            wt.path.display()
        )));
    }
    Ok(None)
}

/// Commits everything trackable as the state before the task.
async fn baseline(wt: &Worktree) -> Result<(), Error> {
    wt.git.run(&wt.path, None, &["add", "--all"]).await?;
    let mut args: Vec<&str> = FALLBACK_IDENTITY.to_vec();
    args.extend([
        "commit",
        "--quiet",
        "--no-verify",
        "--allow-empty",
        "--message=OpenChef: the folder before the task",
    ]);
    wt.git.run(&wt.path, None, &args).await?;
    Ok(())
}

impl Worktree {
    /// Restores a shadow-tracked folder to `commit` (its baseline for `undo`): tracked
    /// files are put back, files the task added are removed; excluded and ignored files
    /// are left alone.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn restore(&self, commit: &str) -> Result<(), Error> {
        self.git
            .run(&self.path, None, &["reset", "--quiet", "--hard", commit])
            .await?;
        self.git
            .run(&self.path, None, &["clean", "--quiet", "--force", "-d"])
            .await?;
        Ok(())
    }

    /// The first commit on the branch: a shadow's baseline.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn root_commit(&self) -> Result<String, Error> {
        let out = self
            .git
            .line(&self.path, &["rev-list", "--max-parents=0", "HEAD"])
            .await?;
        Ok(out.lines().last().unwrap_or_default().to_owned())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, reason = "tests")]

    use std::ffi::OsString;
    use std::path::Path;

    use super::{Tracked, track_with};
    use crate::StepCommit;

    fn env(home: &Path) -> Vec<(OsString, OsString)> {
        let mut env = crate::git::git_env(std::env::vars_os());
        for k in ["HOME", "XDG_CONFIG_HOME", "USERPROFILE"] {
            env.push((OsString::from(k), home.as_os_str().to_owned()));
        }
        env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
        env
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut out: Vec<String> = walk(dir, dir);
        out.sort();
        out
    }

    fn walk(root: &Path, dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(root, &p));
            } else {
                out.push(
                    p.strip_prefix(root)
                        .unwrap()
                        .display()
                        .to_string()
                        .replace('\\', "/"),
                );
            }
        }
        out
    }

    /// D-049: a plain folder is tracked from outside; steps commit, diff and patch
    /// through the shadow; undo restores the baseline; nothing lands in the folder.
    #[tokio::test]
    async fn a_folder_is_tracked_without_touching_it() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let shadows = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("notes.txt"), "one\n").unwrap();
        std::fs::create_dir(folder.path().join("node_modules")).unwrap();
        std::fs::write(folder.path().join("node_modules/x.js"), "x").unwrap();
        let before = files(folder.path());
        let git_dir = shadows.path().join("t1.git");
        let Tracked::Shadow(wt) = track_with(&base, folder.path(), &git_dir, "openchef/t1", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        assert_eq!(
            files(folder.path()),
            before,
            "nothing written into the folder"
        );
        let baseline = wt.head().await.unwrap();
        assert_eq!(wt.root_commit().await.unwrap(), baseline);
        assert!(
            wt.changed().await.unwrap().is_empty(),
            "dependencies are excluded"
        );

        std::fs::write(folder.path().join("notes.txt"), "two\n").unwrap();
        std::fs::write(folder.path().join("new.txt"), "new\n").unwrap();
        let mut changed = wt.changed().await.unwrap();
        changed.sort();
        assert_eq!(changed, ["new.txt", "notes.txt"]);
        let abs = wt.control_dir().join("patches/p.patch");
        assert!(wt.capture_patch(&abs).await.unwrap());
        assert!(
            !abs.starts_with(folder.path()),
            "patches stay out of the folder"
        );
        assert!(wt.diff(10_000).await.unwrap().contains("+two"));
        let commit = StepCommit {
            task: "t1".into(),
            step: 1,
            subject: "edit".into(),
            agent: "opus".into(),
            pool: "p".into(),
        };
        let sha = wt.commit_step(&baseline, &commit).await.unwrap();
        assert_ne!(sha, baseline);
        assert!(
            wt.diff_from(&baseline, 10_000)
                .await
                .unwrap()
                .contains("new.txt")
        );

        wt.restore(&baseline).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.path().join("notes.txt")).unwrap(),
            "one\n"
        );
        assert!(!folder.path().join("new.txt").exists(), "added files go");
        assert!(
            folder.path().join("node_modules/x.js").exists(),
            "excluded files stay"
        );

        let again = track_with(&base, folder.path(), &git_dir, "openchef/t1", None)
            .await
            .unwrap();
        assert!(matches!(again, Tracked::Shadow(_)), "reopened for recovery");
    }

    #[tokio::test]
    async fn home_and_huge_folders_are_not_tracked() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t2.git");
        let got = track_with(
            &base,
            home.path(),
            &git_dir,
            "openchef/t2",
            Some(home.path()),
        )
        .await
        .unwrap();
        assert!(matches!(got, Tracked::TooLarge { .. }), "the home folder");
        assert!(!git_dir.exists());

        let folder = tempfile::tempdir().unwrap();
        for i in 0..=super::MAX_FILES {
            std::fs::write(folder.path().join(format!("f{i}")), "").unwrap();
        }
        let got = track_with(&base, folder.path(), &git_dir, "openchef/t2", None)
            .await
            .unwrap();
        let Tracked::TooLarge { reason } = got else {
            panic!("too many files")
        };
        assert!(reason.contains("files"), "{reason}");
        assert!(!git_dir.exists(), "nothing half-made stays");
    }
}
