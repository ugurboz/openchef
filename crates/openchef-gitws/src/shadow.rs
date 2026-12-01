//! Shadow tracking (D-049): a folder that is not a git repository, tracked by a private
//! git directory whose work tree is the folder itself. Agents work in place; OpenChef
//! commits, diffs and captures patches through the shadow as in a task worktree, writes
//! nothing into the folder, and never throws work in it away except on the user's
//! `undo`, which removes only what the task added. The shadow keeps the user's own git
//! configuration out, so a restore gives back the bytes the baseline recorded.

use std::collections::BTreeSet;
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

/// In the control directory: written last when a shadow starts, saying whether it
/// tracks the folder. A shadow without it was cut short (a crash) and starts again.
const READY: &str = "ready";
const READY_TRACKED: &str = "tracked\n";
const READY_UNTRACKED: &str = "untracked\n";
/// In the control directory: the folder's empty directories at the baseline, which git
/// cannot record, so a restore keeps them (NUL-separated, relative, `/`-separated).
const EMPTY_DIRS: &str = "empty-dirs";
/// In the control directory: an empty directory, used as `git init`'s template, as the
/// hooks directory, as the files of no global excludes or attributes, and as the work
/// tree of a shadow that tracks nothing.
const EMPTY: &str = "empty";

/// Shadow settings that keep the user's git configuration out: no line-ending
/// conversion (Git for Windows defaults to `core.autocrlf=true`), no signing that could
/// fail the baseline, no file system monitor, long paths on Windows, no automatic
/// garbage collection in the background.
const ISOLATION: &[(&str, &str)] = &[
    ("core.autocrlf", "false"),
    ("core.safecrlf", "false"),
    ("core.fsmonitor", "false"),
    ("core.longpaths", "true"),
    ("commit.gpgsign", "false"),
    ("tag.gpgsign", "false"),
    ("gc.auto", "0"),
];

/// Shadow attributes: files are stored as they are, with no line-ending conversion,
/// clean/smudge filters (Git LFS) or keyword expansion.
const ATTRIBUTES: &str = "* -text -filter -ident\n";

/// What tracking a folder found.
#[derive(Debug)]
pub enum Tracked {
    /// The folder is tracked; work in it through this worktree.
    Shadow(Worktree),
    /// Too big (or a root like the home directory) to track: the agent works in place
    /// and this worktree tracks nothing (empty commits and diffs, and nothing is ever
    /// reset or removed).
    Untracked {
        /// The shadow that tracks nothing.
        wt: Worktree,
        /// Why, for the user.
        reason: String,
    },
}

/// Where a shadow's control files live: beside its git directory.
fn control_dir(git_dir: &Path) -> PathBuf {
    let mut name = git_dir.as_os_str().to_owned();
    name.push(".control");
    PathBuf::from(name)
}

/// The shadow's worktree. One that tracks nothing gets an empty work tree, so git sees
/// no file of the folder whatever its own `.gitignore` says.
fn worktree(
    base: &[(OsString, OsString)],
    folder: &Path,
    git_dir: &Path,
    branch: &str,
    tracked: bool,
) -> Worktree {
    let control = control_dir(git_dir);
    let work_tree = if tracked {
        folder.to_path_buf()
    } else {
        control.join(EMPTY)
    };
    let mut env = base.to_vec();
    env.push((OsString::from("GIT_DIR"), git_dir.as_os_str().to_owned()));
    env.push((
        OsString::from("GIT_WORK_TREE"),
        work_tree.as_os_str().to_owned(),
    ));
    Worktree {
        path: folder.to_path_buf(),
        branch: branch.to_owned(),
        git: Git::from_env(env),
        control,
        in_place: true,
    }
}

/// Whether `folder` is a root nobody should track whole: `/` or the user's home.
#[must_use]
pub fn is_root(folder: &Path, home: Option<&Path>) -> bool {
    folder.parent().is_none() || home.is_some_and(|h| crate::worktree::same_path(folder, h))
}

/// Starts tracking `folder` with a shadow git directory at `git_dir` on `branch`, with a
/// baseline commit of everything trackable. Idempotent for recovery: a finished shadow
/// is reopened as it is. `home` is the user's home directory, never tracked whole.
///
/// # Errors
///
/// [`Error::Invalid`] for relative paths and for a folder holding another git
/// repository; git and file system failures.
pub async fn track_folder(
    folder: &Path,
    git_dir: &Path,
    branch: &str,
    home: Option<&Path>,
) -> Result<Tracked, Error> {
    let base = crate::git::git_env(std::env::vars_os());
    track_with(&base, folder, git_dir, branch, home).await
}

/// The shadow at `git_dir` if it was started and finished, without starting one (for
/// `undo`, which must not take a new baseline).
///
/// # Errors
///
/// When its state cannot be read.
pub fn open_folder(folder: &Path, git_dir: &Path, branch: &str) -> Result<Option<Tracked>, Error> {
    let base = crate::git::git_env(std::env::vars_os());
    opened(&base, folder, git_dir, branch)
}

fn opened(
    base: &[(OsString, OsString)],
    folder: &Path,
    git_dir: &Path,
    branch: &str,
) -> Result<Option<Tracked>, Error> {
    let ready = control_dir(git_dir).join(READY);
    let state = match std::fs::read_to_string(&ready) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(format!("read {}", ready.display()), e)),
    };
    Ok(Some(if state == READY_UNTRACKED {
        Tracked::Untracked {
            wt: worktree(base, folder, git_dir, branch, false),
            reason: format!("{} is not tracked", folder.display()),
        }
    } else {
        Tracked::Shadow(worktree(base, folder, git_dir, branch, true))
    }))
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
    if let Some(done) = opened(base, folder, git_dir, branch)? {
        return Ok(done);
    }
    // Nothing, or a start cut short: begin again from scratch.
    remove_shadow(git_dir);
    let outcome = start(base, folder, git_dir, branch, is_root(folder, home)).await;
    if outcome.is_err() {
        remove_shadow(git_dir);
    }
    outcome
}

/// Removes a shadow's git and control directories; what is not there is fine.
fn remove_shadow(git_dir: &Path) {
    for dir in [git_dir.to_path_buf(), control_dir(git_dir)] {
        // A missing directory is the goal; any other failure surfaces when the next
        // start creates it.
        drop(std::fs::remove_dir_all(dir));
    }
}

/// Creates the shadow and its baseline; a root or too big folder gets one that tracks
/// nothing. The ready mark comes last.
async fn start(
    base: &[(OsString, OsString)],
    folder: &Path,
    git_dir: &Path,
    branch: &str,
    root: bool,
) -> Result<Tracked, Error> {
    let control = control_dir(git_dir);
    let empty = control.join(EMPTY);
    std::fs::create_dir_all(&empty)
        .map_err(|e| Error::io(format!("create {}", empty.display()), e))?;
    let wt = worktree(base, folder, git_dir, branch, true);
    init(&wt, git_dir, branch).await?;
    let reason = if root {
        Some(format!(
            "{} is a whole home or root folder; work there is not tracked",
            folder.display()
        ))
    } else {
        too_big(&wt).await?
    };
    let (tracked, wt) = match &reason {
        None => (Tracked::Shadow(wt.clone()), wt),
        Some(why) => {
            let wt = worktree(base, folder, git_dir, branch, false);
            (
                Tracked::Untracked {
                    wt: wt.clone(),
                    reason: why.clone(),
                },
                wt,
            )
        }
    };
    baseline(&wt).await?;
    if reason.is_none() {
        record_empty_dirs(&wt).await?;
    }
    let mark = if reason.is_none() {
        READY_TRACKED
    } else {
        READY_UNTRACKED
    };
    std::fs::write(control.join(READY), mark).map_err(|e| Error::io("mark the shadow ready", e))?;
    Ok(tracked)
}

/// Creates the shadow repository, isolated from the user's git configuration.
async fn init(wt: &Worktree, git_dir: &Path, branch: &str) -> Result<(), Error> {
    let empty = wt.control.join(EMPTY);
    let template = format!("--template={}", empty.display());
    wt.git
        .run(&wt.path, None, &["init", "--quiet", &template])
        .await?;
    let head = format!("refs/heads/{branch}");
    wt.git
        .run(&wt.path, None, &["symbolic-ref", "HEAD", &head])
        .await?;
    let empty_file = wt.control.join("none");
    std::fs::write(&empty_file, "").map_err(|e| Error::io("write the shadow's empty file", e))?;
    let paths = [
        ("core.hooksPath", empty.display().to_string()),
        ("core.excludesFile", empty_file.display().to_string()),
        ("core.attributesFile", empty_file.display().to_string()),
    ];
    let settings = ISOLATION
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .chain(paths.into_iter().map(|(k, v)| (k.to_owned(), v)));
    for (key, value) in settings {
        wt.git
            .run(&wt.path, None, &["config", "--local", &key, &value])
            .await?;
    }
    let info = git_dir.join("info");
    std::fs::create_dir_all(&info)
        .map_err(|e| Error::io(format!("create {}", info.display()), e))?;
    std::fs::write(info.join("exclude"), DEFAULT_EXCLUDES.join("\n") + "\n")
        .map_err(|e| Error::io("write the shadow's excludes", e))?;
    std::fs::write(info.join("attributes"), ATTRIBUTES)
        .map_err(|e| Error::io("write the shadow's attributes", e))
}

/// `Some(reason)` when the folder has too much to track. A git repository inside the
/// folder is refused: its files would be invisible to review and undo.
async fn too_big(wt: &Worktree) -> Result<Option<String>, Error> {
    let out = wt
        .git
        .run(
            &wt.path,
            None,
            &["ls-files", "--others", "--exclude-standard", "-z"],
        )
        .await?;
    let entries: Vec<&[u8]> = out.split(|b| *b == 0).filter(|f| !f.is_empty()).collect();
    // git lists a repository it finds inside the work tree as a directory.
    if let Some(repo) = entries.iter().find(|e| e.ends_with(b"/")) {
        return Err(Error::Invalid(format!(
            "{} holds the git repository {}; run the task inside that repository, or              in a folder without one",
            wt.path.display(),
            relative(repo).display()
        )));
    }
    if entries.len() > MAX_FILES {
        return Ok(Some(format!(
            "{} has more than {MAX_FILES} files to track; work there is not tracked",
            wt.path.display()
        )));
    }
    let mut bytes: u64 = 0;
    for e in &entries {
        let p = wt.path.join(relative(e));
        let len = match std::fs::symlink_metadata(&p) {
            Ok(m) => m.len(),
            // Gone since git listed it: nothing to track.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => return Err(Error::io(format!("stat {}", p.display()), err)),
        };
        bytes = bytes.saturating_add(len);
        if bytes > MAX_BYTES {
            return Ok(Some(format!(
                "{} holds more than 1 GiB to track; work there is not tracked",
                wt.path.display()
            )));
        }
    }
    Ok(None)
}

/// A path git printed with `-z` (relative, `/`-separated, unquoted), as the file system
/// names it: raw bytes on Unix, where names need not be UTF-8; UTF-8 on Windows, which
/// is what git prints there.
fn relative(raw: &[u8]) -> PathBuf {
    let raw = raw.strip_suffix(b"/").unwrap_or(raw);
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(std::ffi::OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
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

/// Records the folder's empty directories after the baseline: everything else git now
/// tracks, so the untracked directories it lists are exactly the empty ones.
async fn record_empty_dirs(wt: &Worktree) -> Result<(), Error> {
    let out = wt
        .git
        .run(
            &wt.path,
            None,
            &[
                "ls-files",
                "--others",
                "--directory",
                "--exclude-standard",
                "-z",
            ],
        )
        .await?;
    std::fs::write(wt.control.join(EMPTY_DIRS), out)
        .map_err(|e| Error::io("record the folder's empty directories", e))
}

impl Worktree {
    /// Restores a shadow-tracked folder to `commit`: tracked files are put back, and
    /// the files the task added are removed, with the directories that only held them.
    /// Excluded and ignored files, and the folder's own empty directories, are left
    /// alone. A shadow that tracks nothing changes nothing.
    ///
    /// # Errors
    ///
    /// When git or the file system fails.
    pub async fn restore(&self, commit: &str) -> Result<(), Error> {
        self.git
            .run(&self.path, None, &["reset", "--quiet", "--hard", commit])
            .await?;
        let out = self
            .git
            .run(
                &self.path,
                None,
                &["ls-files", "--others", "--exclude-standard", "-z"],
            )
            .await?;
        let mut parents = BTreeSet::new();
        let added = out
            .split(|b| *b == 0)
            .filter(|f| !f.is_empty())
            // A repository the agent made in the folder is never deleted wholesale.
            .filter(|f| !f.ends_with(b"/"))
            .map(relative);
        for rel in added {
            let p = self.path.join(&rel);
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io(format!("remove {}", p.display()), e)),
            }
            let mut dir = rel.parent();
            while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                parents.insert(d.to_path_buf());
                dir = d.parent();
            }
        }
        self.prune(parents)
    }

    /// Removes the directories in `dirs` (relative) that are now empty and were not
    /// empty directories of the folder at the baseline, deepest first.
    fn prune(&self, dirs: BTreeSet<PathBuf>) -> Result<(), Error> {
        let recorded = std::fs::read(self.control.join(EMPTY_DIRS)).unwrap_or_default();
        let keep: BTreeSet<PathBuf> = recorded
            .split(|b| *b == 0)
            .filter(|d| !d.is_empty())
            .map(relative)
            .collect();
        let mut dirs: Vec<PathBuf> = dirs.into_iter().collect();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        for rel in dirs {
            if keep.contains(&rel) {
                continue;
            }
            let p = self.path.join(&rel);
            let empty = std::fs::read_dir(&p).is_ok_and(|mut d| d.next().is_none());
            if empty {
                std::fs::remove_dir(&p)
                    .map_err(|e| Error::io(format!("remove {}", p.display()), e))?;
            }
        }
        Ok(())
    }

    /// Records the folder as it is now in a commit kept under `refname`, so a restore
    /// that follows loses nothing; returns the commit.
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn snapshot(&self, message: &str, refname: &str) -> Result<String, Error> {
        self.git.run(&self.path, None, &["add", "--all"]).await?;
        let message = format!("--message={message}");
        let mut args: Vec<&str> = FALLBACK_IDENTITY.to_vec();
        args.extend([
            "commit",
            "--quiet",
            "--no-verify",
            "--allow-empty",
            &message,
        ]);
        self.git.run(&self.path, None, &args).await?;
        let sha = self.head().await?;
        self.git
            .run(&self.path, None, &["update-ref", refname, &sha])
            .await?;
        Ok(sha)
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

    use super::{Tracked, opened, track_with};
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

    /// A root or a huge folder gets a shadow that tracks nothing: empty commits and
    /// diffs, recognised again on recovery, and undo leaves every file alone.
    #[tokio::test]
    async fn home_and_huge_folders_are_not_tracked() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        std::fs::write(home.path().join("mine.txt"), "keep\n").unwrap();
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
        let Tracked::Untracked { wt, .. } = got else {
            panic!("the home folder is not tracked")
        };
        let baseline = wt.head().await.unwrap();
        std::fs::write(home.path().join("new.txt"), "new\n").unwrap();
        assert!(wt.changed().await.unwrap().is_empty(), "nothing is tracked");
        assert_eq!(wt.diff_from(&baseline, 10_000).await.unwrap(), "");
        wt.restore(&baseline).await.unwrap();
        assert!(home.path().join("new.txt").exists(), "undo removes nothing");
        assert!(home.path().join("mine.txt").exists());
        let again = track_with(
            &base,
            home.path(),
            &git_dir,
            "openchef/t2",
            Some(home.path()),
        )
        .await
        .unwrap();
        assert!(
            matches!(again, Tracked::Untracked { .. }),
            "recovery knows it"
        );

        let folder = tempfile::tempdir().unwrap();
        for i in 0..=super::MAX_FILES {
            std::fs::write(folder.path().join(format!("f{i}")), "").unwrap();
        }
        let git_dir = shadows.path().join("t3.git");
        let got = track_with(&base, folder.path(), &git_dir, "openchef/t3", None)
            .await
            .unwrap();
        let Tracked::Untracked { wt, reason } = got else {
            panic!("too many files")
        };
        assert!(reason.contains("files"), "{reason}");
        assert!(wt.changed().await.unwrap().is_empty(), "nothing is tracked");
    }

    /// Review of #102: the user's git settings stay out of the shadow (line endings,
    /// signing, global excludes), so a restore gives back the baseline's bytes; the
    /// folder's own empty directories survive it, the task's new ones do not.
    #[tokio::test]
    async fn a_restore_keeps_bytes_and_the_folders_empty_directories() {
        let home = tempfile::tempdir().unwrap();
        let globals = home.path().join("global-excludes");
        std::fs::write(&globals, "*.secret\n").unwrap();
        let globals = globals.display().to_string().replace('\\', "/");
        std::fs::write(
            home.path().join(".gitconfig"),
            format!(
                "[core]\n\tautocrlf = true\n\texcludesFile = {globals}\n[commit]\n\tgpgsign = true\n"
            ),
        )
        .unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let f = folder.path();
        std::fs::write(f.join("lf.txt"), "a\nb\n").unwrap();
        std::fs::write(f.join("crlf.txt"), "a\r\nb\r\n").unwrap();
        std::fs::write(f.join("keep.secret"), "mine\n").unwrap();
        std::fs::create_dir_all(f.join("drafts")).unwrap();
        std::fs::create_dir_all(f.join("inbox/empty")).unwrap();
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t4.git");
        let Tracked::Shadow(wt) = track_with(&base, f, &git_dir, "openchef/t4", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        let baseline = wt.head().await.unwrap();
        assert!(wt.changed().await.unwrap().is_empty(), "everything tracked");

        std::fs::write(f.join("lf.txt"), "changed\n").unwrap();
        std::fs::write(f.join("crlf.txt"), "changed\n").unwrap();
        std::fs::remove_file(f.join("keep.secret")).unwrap();
        std::fs::create_dir_all(f.join("new/deep")).unwrap();
        std::fs::write(f.join("new/deep/x.txt"), "x").unwrap();
        std::fs::write(f.join("drafts/agent.txt"), "x").unwrap();
        wt.restore(&baseline).await.unwrap();

        let bytes = |name: &str| std::fs::read(f.join(name)).unwrap();
        assert_eq!(
            bytes("lf.txt"),
            b"a\nb\n",
            "no CRLF from the user's autocrlf"
        );
        assert_eq!(bytes("crlf.txt"), b"a\r\nb\r\n");
        assert_eq!(
            bytes("keep.secret"),
            b"mine\n",
            "global excludes do not apply"
        );
        assert!(!f.join("new").exists(), "the task's directories go");
        assert!(
            f.join("drafts").is_dir(),
            "the user's empty directory stays"
        );
        assert!(!f.join("drafts/agent.txt").exists());
        assert!(f.join("inbox/empty").is_dir());
    }

    /// A shadow that tracks nothing sees no file even when the folder's own
    /// `.gitignore` would bring files back in.
    #[tokio::test]
    async fn an_untracked_shadow_ignores_the_folders_gitignore() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        std::fs::write(home.path().join(".gitignore"), "!*.md\n").unwrap();
        std::fs::write(home.path().join("a.md"), "mine\n").unwrap();
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t5.git");
        let got = track_with(
            &base,
            home.path(),
            &git_dir,
            "openchef/t5",
            Some(home.path()),
        )
        .await
        .unwrap();
        let Tracked::Untracked { wt, .. } = got else {
            panic!("the home folder is not tracked")
        };
        let baseline = wt.head().await.unwrap();
        std::fs::write(home.path().join("b.md"), "new\n").unwrap();
        assert!(wt.changed().await.unwrap().is_empty(), "nothing is tracked");
        assert_eq!(wt.diff_from(&baseline, 10_000).await.unwrap(), "");
        wt.restore(&baseline).await.unwrap();
        assert!(home.path().join("b.md").exists() && home.path().join("a.md").exists());
    }

    /// A start cut short (a crash before the ready mark) starts again; `opened` finds
    /// only finished shadows.
    #[tokio::test]
    async fn a_start_cut_short_starts_again() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("notes.txt"), "one\n").unwrap();
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t6.git");
        assert!(
            opened(&base, folder.path(), &git_dir, "openchef/t6")
                .unwrap()
                .is_none()
        );
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::write(git_dir.join("HEAD"), "ref: refs/heads/openchef/t6\n").unwrap();
        let got = track_with(&base, folder.path(), &git_dir, "openchef/t6", None)
            .await
            .unwrap();
        let Tracked::Shadow(wt) = got else {
            panic!("tracked after starting again")
        };
        assert_eq!(wt.root_commit().await.unwrap(), wt.head().await.unwrap());
        assert!(matches!(
            opened(&base, folder.path(), &git_dir, "openchef/t6").unwrap(),
            Some(Tracked::Shadow(_))
        ));
    }

    /// The size guard also counts bytes: more than 1 GiB to track is not tracked (a
    /// sparse file keeps the test fast).
    #[tokio::test]
    async fn more_than_a_gibibyte_is_not_tracked() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let big = std::fs::File::create(folder.path().join("video.raw")).unwrap();
        big.set_len(super::MAX_BYTES + 1).unwrap();
        drop(big);
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t8.git");
        let got = track_with(&base, folder.path(), &git_dir, "openchef/t8", None)
            .await
            .unwrap();
        let Tracked::Untracked { reason, .. } = got else {
            panic!("too many bytes")
        };
        assert!(reason.contains("1 GiB"), "{reason}");
    }

    /// A repository inside the folder would be invisible to review and undo.
    #[tokio::test]
    async fn a_repository_inside_the_folder_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let sub = folder.path().join("project");
        std::fs::create_dir_all(&sub).unwrap();
        let made = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&sub)
            .output()
            .unwrap();
        assert!(made.status.success());
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t7.git");
        let err = track_with(&base, folder.path(), &git_dir, "openchef/t7", None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("git repository project"), "{err}");
        assert!(!git_dir.exists(), "nothing half-made stays");
    }
}
