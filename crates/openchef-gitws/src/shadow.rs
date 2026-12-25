//! Shadow tracking (D-049): a folder that is not a git repository, tracked by a private
//! git directory whose work tree is the folder itself. Agents work in place; OpenChef
//! commits, diffs and captures patches through the shadow as in a task worktree, writes
//! nothing into the folder, and never throws work in it away except on the user's
//! `undo`, which removes only what the task added. The shadow keeps the user's own git
//! configuration out, so a restore gives back the bytes the baseline recorded.
//!
//! What a restore to the baseline gives back (#105): the contents of every tracked
//! file, the files the task deleted, the folder's own empty directories, and each
//! tracked file's permissions as the baseline found them (the mode bits on Unix, the
//! read-only attribute on Windows). It does not give back: files the folder's
//! `.gitignore` or [`DEFAULT_EXCLUDES`] leave out (they are never tracked, so a change
//! to them is neither reviewed nor undone); owners, timestamps, extended attributes,
//! Windows ACLs and alternate data streams; and hard links (a restored file is a new
//! file). A `.gitignore` is always tracked, even one that ignores itself, so a change to
//! the ignore rules is always a reviewed change and undone with the rest.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use crate::commit::FALLBACK_IDENTITY;
use crate::git::Git;
use crate::size::{Scope, Size};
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
    ".pytest_cache/",
    ".mypy_cache/",
    ".ruff_cache/",
    ".tox/",
    "*.pyc",
    "*.pyo",
];

/// What to do with a git repository inside the folder (a submodule, a clone).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inside {
    /// Refuse the folder: its files would be invisible to review and undo.
    Refuse,
    /// Track the rest and leave the repository alone.
    Skip,
}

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
/// In the control directory: each tracked file's permissions at the baseline, which git
/// keeps only as the executable bit (`<octal mode> <relative path>`, NUL-terminated).
const MODES: &str = "modes";
/// The file whose rules decide what a shadow ignores; always tracked (#105).
const IGNORE_FILE: &[u8] = b".gitignore";
/// In the control directory: present when the shadow tracks every `.gitignore` from
/// its baseline on. A shadow started before (#105) lacks it and never stages one, so a
/// self-ignoring `.gitignore` its baseline left out is not taken for the task's.
const PINS: &str = "pins-ignore-files";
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
/// is reopened as it is. `home` is the user's home directory, never tracked whole. The
/// size guard counts on a blocking thread and stops at the first limit passed; `cancel`
/// stops the count and the baseline, leaving no shadow behind.
///
/// # Errors
///
/// [`Error::Invalid`] for relative paths and, with [`Inside::Refuse`], for a folder
/// holding another git repository; [`Error::Cancelled`]; git and file system failures.
pub async fn track_folder(
    folder: &Path,
    git_dir: &Path,
    branch: &str,
    home: Option<&Path>,
    inside: Inside,
    cancel: &CancellationToken,
) -> Result<Tracked, Error> {
    let base = crate::git::git_env(std::env::vars_os());
    track_with(&base, folder, git_dir, branch, home, inside, cancel).await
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
    inside: Inside,
    cancel: &CancellationToken,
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
    forget_folder(git_dir);
    let wt = worktree(base, folder, git_dir, branch, true);
    let root = is_root(folder, home);
    let outcome = start(base, wt, git_dir, root, inside, cancel).await;
    if outcome.is_err() {
        forget_folder(git_dir);
    }
    outcome
}

/// Removes a shadow's git and control directories; what is not there is fine.
pub fn forget_folder(git_dir: &Path) {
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
    wt: Worktree,
    git_dir: &Path,
    root: bool,
    inside: Inside,
    cancel: &CancellationToken,
) -> Result<Tracked, Error> {
    let (folder, branch) = (wt.path.clone(), wt.branch.clone());
    let control = control_dir(git_dir);
    let empty = control.join(EMPTY);
    std::fs::create_dir_all(&empty)
        .map_err(|e| Error::io(format!("create {}", empty.display()), e))?;
    std::fs::write(control.join(PINS), "")
        .map_err(|e| Error::io("mark the shadow as tracking ignore files", e))?;
    init(&wt, git_dir, &branch).await?;
    let reason = if root {
        Some(format!(
            "{} is a whole home or root folder; work there is not tracked",
            folder.display()
        ))
    } else {
        too_big(&wt, git_dir, inside, cancel).await?
    };
    let (tracked, wt) = match &reason {
        None => (Tracked::Shadow(wt.clone()), wt),
        Some(why) => {
            let wt = worktree(base, &folder, git_dir, &branch, false);
            (
                Tracked::Untracked {
                    wt: wt.clone(),
                    reason: why.clone(),
                },
                wt,
            )
        }
    };
    baseline(&wt, cancel).await?;
    if reason.is_none() {
        record_empty_dirs(&wt).await?;
        record_modes(&wt).await?;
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

/// `Some(reason)` when the folder has too much to track. The count stops at the first
/// limit passed, so a repository past it in a folder too big to track anyway is not
/// looked for.
async fn too_big(
    wt: &Worktree,
    git_dir: &Path,
    inside: Inside,
    cancel: &CancellationToken,
) -> Result<Option<String>, Error> {
    let excludes = git_dir.join("info").join("exclude");
    let mut skipped = BTreeSet::new();
    loop {
        match crate::size::measure(wt, Scope::Baseline, cancel).await? {
            Size::Fits => return Ok(None),
            Size::TooBig(why) => return Ok(Some(format!("{why}; work there is not tracked"))),
            // Found again although excluded: a name the rule could not express.
            Size::Repository(repo) if inside == Inside::Skip && skipped.insert(repo.clone()) => {
                let mut rules = std::fs::read_to_string(&excludes)
                    .map_err(|e| Error::io("read the shadow's excludes", e))?;
                rules.push_str(&exact_rule(&repo));
                std::fs::write(&excludes, rules)
                    .map_err(|e| Error::io("write the shadow's excludes", e))?;
            }
            Size::Repository(repo) => {
                return Err(Error::Invalid(format!(
                    "{} holds the git repository {}; run the task inside that repository, or in a folder without one",
                    wt.path.display(),
                    repo.display()
                )));
            }
        }
    }
}

/// The ignore rule for exactly the directory `dir` (relative).
fn exact_rule(dir: &Path) -> String {
    let mut rule = String::from("/");
    for c in dir.to_string_lossy().replace('\\', "/").chars() {
        if matches!(c, '*' | '?' | '[' | ' ') {
            rule.push('\\');
        }
        rule.push(c);
    }
    rule.push_str("/\n");
    rule
}

/// A path git printed with `-z` (relative, `/`-separated, unquoted), as the file system
/// names it: raw bytes on Unix, where names need not be UTF-8; UTF-8 on Windows, which
/// is what git prints there.
pub(crate) fn relative(raw: &[u8]) -> PathBuf {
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

/// Commits everything trackable as the state before the task; `cancel` stops git (up to
/// 1 GiB to hash).
async fn baseline(wt: &Worktree, cancel: &CancellationToken) -> Result<(), Error> {
    wt.pin_ignore_files().await?;
    wt.git
        .run_until(&wt.path, None, &["add", "--all"], cancel)
        .await?;
    let mut args: Vec<&str> = FALLBACK_IDENTITY.to_vec();
    args.extend([
        "commit",
        "--quiet",
        "--no-verify",
        "--allow-empty",
        "--message=OpenChef: the folder before the task",
    ]);
    wt.git.run_until(&wt.path, None, &args, cancel).await?;
    Ok(())
}

/// Records each tracked file's permissions after the baseline, which git keeps only as
/// the executable bit, so undo can give them back.
async fn record_modes(wt: &Worktree) -> Result<(), Error> {
    let out = wt.git.run(&wt.path, None, &["ls-files", "-z"]).await?;
    let (folder, file) = (wt.path.clone(), wt.control.join(MODES));
    // A stat per tracked file: on a blocking thread, not a runtime worker.
    tokio::task::spawn_blocking(move || write_modes(&out, &folder, &file))
        .await
        .map_err(|e| Error::io("record the folder's file modes", std::io::Error::other(e)))?
}

/// Writes the permissions of the files in `listed` (`git ls-files -z`, relative to
/// `folder`) to `file`.
fn write_modes(listed: &[u8], folder: &Path, file: &Path) -> Result<(), Error> {
    let mut record = Vec::new();
    for raw in listed.split(|b| *b == 0).filter(|f| !f.is_empty()) {
        let p = folder.join(relative(raw));
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue; // gone since: nothing to give back
        };
        if !meta.is_file() {
            continue;
        }
        record.extend_from_slice(format!("{:o} ", mode_of(&meta)).as_bytes());
        record.extend_from_slice(raw);
        record.push(0);
    }
    std::fs::write(file, record).map_err(|e| Error::io("record the folder's file modes", e))
}

/// A file's permissions as recorded: the mode bits on Unix.
#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    meta.permissions().mode() & 0o7777
}

/// A file's permissions as recorded: the read-only attribute on Windows, spelled as a
/// mode (`444` read-only, `666` writable).
#[cfg(not(unix))]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o666
    }
}

#[cfg(unix)]
fn set_mode(p: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(p: &Path, mode: u32) -> std::io::Result<()> {
    let mut perms = std::fs::metadata(p)?.permissions();
    perms.set_readonly(mode & 0o222 == 0);
    std::fs::set_permissions(p, perms)
}

/// Gives each file recorded at the baseline (in `file`, relative to `folder`) its
/// permissions back where they differ. A shadow from before modes were recorded has no
/// record and changes nothing.
fn restore_modes(folder: &Path, file: &Path) -> Result<(), Error> {
    let record = match std::fs::read(file) {
        Ok(r) => r,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read the folder's file modes", e)),
    };
    for entry in record.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let Some(space) = entry.iter().position(|b| *b == b' ') else {
            continue;
        };
        let (mode, raw) = (&entry[..space], &entry[space + 1..]);
        let Some(mode) = std::str::from_utf8(mode)
            .ok()
            .and_then(|m| u32::from_str_radix(m, 8).ok())
        else {
            continue;
        };
        let p = folder.join(relative(raw));
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue; // not there after the restore: nothing to set
        };
        if meta.is_file() && mode_of(&meta) != mode {
            set_mode(&p, mode).map_err(|e| Error::io(format!("chmod {}", p.display()), e))?;
        }
    }
    Ok(())
}

/// What [`Worktree::take_out`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum TakenOut {
    /// These files are back as they were.
    Files(Vec<String>),
    /// Nothing changed: these files were changed again since.
    ChangedSince(Vec<String>),
}

/// Removes a file; one that is gone already is fine.
fn remove_file(p: &Path) -> Result<(), Error> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(Error::io(format!("remove {}", p.display()), e))
        }
        _ => Ok(()),
    }
}

/// Whether git's `-z` path names a `.gitignore`.
fn is_ignore_file(raw: &[u8]) -> bool {
    raw == IGNORE_FILE
        || raw
            .strip_suffix(IGNORE_FILE)
            .is_some_and(|dir| dir.ends_with(b"/"))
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
    /// For a shadow: stages every `.gitignore` the folder's own rules hide (one that
    /// ignores itself, or a new directory's that ignores all of it), so a change to the
    /// ignore rules always shows in `changed`, diffs and commits, and a restore removes
    /// a new one before it looks for the files that one hid (#105). A `.gitignore` in a
    /// directory that is ignored as a whole changes nothing git sees and is left alone,
    /// as git does not look into such a directory. Nothing to do in a task worktree.
    pub(crate) async fn pin_ignore_files(&self) -> Result<(), Error> {
        if !self.in_place || !self.control.join(PINS).exists() {
            return Ok(());
        }
        let out = self
            .git
            .run(
                &self.path,
                None,
                &[
                    "ls-files",
                    "--others",
                    "--ignored",
                    "--exclude-standard",
                    "--directory",
                    "-z",
                ],
            )
            .await?;
        let mut spec: Vec<u8> = Vec::new();
        for raw in out.split(|b| *b == 0).filter(|e| is_ignore_file(e)) {
            spec.extend_from_slice(raw);
            spec.push(0);
        }
        if spec.is_empty() {
            return Ok(());
        }
        self.git
            .run(
                &self.path,
                Some(&spec),
                &[
                    "add",
                    "--force",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
            )
            .await?;
        Ok(())
    }

    /// Restores a shadow-tracked folder to `commit`: tracked files are put back, and
    /// the files the task added are removed, with the directories that only held them.
    /// Excluded files, files the commit's own `.gitignore` hides, and the folder's own empty
    /// directories are left alone; a `.gitignore` the task added goes first, so the files it
    /// hid count as added. Restoring the baseline also gives back each tracked file's permissions as
    /// the baseline recorded them (see the module documentation for what is not given
    /// back). A shadow that tracks nothing changes nothing.
    ///
    /// # Errors
    ///
    /// When git or the file system fails.
    pub async fn restore(&self, commit: &str) -> Result<(), Error> {
        let to_baseline = self.root_commit().await? == commit;
        self.put_back(commit, None).await?;
        if to_baseline {
            let (folder, file) = (self.path.clone(), self.control.join(MODES));
            // A stat per recorded file: on a blocking thread, not a runtime worker.
            tokio::task::spawn_blocking(move || restore_modes(&folder, &file))
                .await
                .map_err(|e| Error::io("restore file modes", std::io::Error::other(e)))??;
        }
        Ok(())
    }

    /// Puts the files that differ between `before` and `after` back as `before` has them.
    /// Every other file stays. `now` is a snapshot of the folder as it is: when one of
    /// those files changed again since `after`, nothing is changed.
    ///
    /// # Errors
    ///
    /// When git or the file system fails.
    pub async fn take_out(&self, before: &str, after: &str, now: &str) -> Result<TakenOut, Error> {
        let mine = self.between(before, after).await?;
        let since = self.between(after, now).await?;
        let named = |f: &Vec<u8>| relative(f).display().to_string();
        let again: Vec<String> = mine.intersection(&since).map(named).collect();
        if !again.is_empty() {
            return Ok(TakenOut::ChangedSince(again));
        }
        self.put_back(before, Some(&mine)).await?;
        Ok(TakenOut::Files(mine.iter().map(named).collect()))
    }

    /// The files that differ between two commits, as git's raw paths.
    async fn between(&self, from: &str, to: &str) -> Result<BTreeSet<Vec<u8>>, Error> {
        self.listed(&["diff", "--name-only", "--no-renames", "-z", from, to])
            .await
    }

    /// What a git command lists with `-z`.
    async fn listed(&self, args: &[&str]) -> Result<BTreeSet<Vec<u8>>, Error> {
        let out = self.git.run(&self.path, None, args).await?;
        Ok(out
            .split(|b| *b == 0)
            .filter(|f| !f.is_empty())
            .map(<[u8]>::to_vec)
            .collect())
    }

    /// Makes the files of `only` (every file for `None`) what `commit` holds. A file the
    /// commit does not have is removed only when the commit's own ignore rules show it: one
    /// that they hide was there before and is the user's, whatever the rules became since.
    async fn put_back(&self, commit: &str, only: Option<&BTreeSet<Vec<u8>>>) -> Result<(), Error> {
        let ours = |f: &Vec<u8>| only.is_none_or(|o| o.contains(f));
        self.pin_ignore_files().await?;
        let added = self
            .listed(&[
                "diff",
                "--cached",
                "--name-only",
                "--no-renames",
                "--diff-filter=A",
                "-z",
                commit,
            ])
            .await?;
        // The commit's ignore rules first: they decide which files are looked at.
        for f in added.iter().filter(|f| is_ignore_file(f) && ours(f)) {
            remove_file(&self.path.join(relative(f)))?;
        }
        self.git
            .run(&self.path, None, &["reset", "--quiet", "--mixed", commit])
            .await?;
        let (rules, files): (Vec<_>, Vec<_>) = self
            .listed(&["diff-files", "--name-only", "-z"])
            .await?
            .into_iter()
            .filter(ours)
            .partition(|f| is_ignore_file(f));
        self.check_out(&rules).await?;
        let mut parents = BTreeSet::new();
        for f in self
            .listed(&["ls-files", "--others", "--exclude-standard", "-z"])
            .await?
            .iter()
            // A repository the agent made in the folder is never deleted wholesale.
            .filter(|f| !f.ends_with(b"/") && ours(f))
        {
            let rel = relative(f);
            remove_file(&self.path.join(&rel))?;
            let mut dir = rel.parent();
            while let Some(d) = dir.filter(|d| !d.as_os_str().is_empty()) {
                parents.insert(d.to_path_buf());
                dir = d.parent();
            }
        }
        self.prune(parents)?;
        self.check_out(&files).await
    }

    /// Writes `files` as the index holds them, over whatever is there.
    async fn check_out(&self, files: &[Vec<u8>]) -> Result<(), Error> {
        if files.is_empty() {
            return Ok(());
        }
        let mut spec = files.join(&0);
        spec.push(0);
        self.git
            .run(
                &self.path,
                Some(&spec),
                &["checkout-index", "--force", "--index", "-z", "--stdin"],
            )
            .await?;
        Ok(())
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

    /// Records the folder as it is now in a commit kept under `{refs}/{commit}`, so a
    /// restore that follows loses nothing; returns the commit. Each snapshot has its
    /// own ref: a later one never leaves an earlier one to garbage collection (#132).
    ///
    /// # Errors
    ///
    /// When git fails.
    pub async fn snapshot(&self, message: &str, refs: &str) -> Result<String, Error> {
        self.stage(&self.changed_paths().await?).await?;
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
        let refname = format!("{refs}/{sha}");
        self.git
            .run(&self.path, None, &["update-ref", &refname, &sha])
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

    use tokio_util::sync::CancellationToken;

    use super::{Tracked, opened};
    use crate::StepCommit;

    async fn track_with(
        base: &[(OsString, OsString)],
        folder: &Path,
        git_dir: &Path,
        branch: &str,
        home: Option<&Path>,
    ) -> Result<Tracked, crate::Error> {
        super::track_with(
            base,
            folder,
            git_dir,
            branch,
            home,
            super::Inside::Refuse,
            &CancellationToken::new(),
        )
        .await
    }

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

    /// #132: each snapshot keeps its own ref, and a reset in the user's folder, which
    /// would lose changes with no copy kept, is refused.
    #[tokio::test]
    async fn snapshots_keep_their_own_refs_and_reset_is_refused_in_place() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let shadows = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("notes.txt"), "one\n").unwrap();
        let git_dir = shadows.path().join("t1.git");
        let Tracked::Shadow(wt) = track_with(&base, folder.path(), &git_dir, "openchef/t1", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        let baseline = wt.head().await.unwrap();
        std::fs::write(folder.path().join("notes.txt"), "two\n").unwrap();
        let first = wt.snapshot("first", "refs/openchef/undo").await.unwrap();
        std::fs::write(folder.path().join("notes.txt"), "three\n").unwrap();
        let second = wt.snapshot("second", "refs/openchef/undo").await.unwrap();
        assert_ne!(first, second);
        for sha in [&first, &second] {
            let kept = wt
                .git
                .line(
                    &wt.path,
                    &["rev-parse", &format!("refs/openchef/undo/{sha}")],
                )
                .await
                .unwrap();
            assert_eq!(&kept, sha);
        }
        let refused = wt.reset_to(&baseline).await.unwrap_err();
        assert!(
            matches!(refused, crate::Error::Invalid(ref m) if m.contains("user's own folder")),
            "{refused}"
        );
        assert_eq!(
            std::fs::read_to_string(folder.path().join("notes.txt")).unwrap(),
            "three\n",
            "the folder is left as it was"
        );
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

    /// #105: admission's size scan and baseline stop when cancelled, leaving no shadow.
    #[tokio::test]
    async fn a_cancelled_start_leaves_nothing() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("notes.txt"), "one\n").unwrap();
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t9.git");
        let cancel = CancellationToken::new();
        cancel.cancel();
        let got = super::track_with(
            &base,
            folder.path(),
            &git_dir,
            "openchef/t9",
            None,
            super::Inside::Refuse,
            &cancel,
        )
        .await;
        assert!(matches!(got, Err(crate::Error::Cancelled)), "{got:?}");
        assert!(!git_dir.exists(), "nothing half-made stays");
        assert!(
            opened(&base, folder.path(), &git_dir, "openchef/t9")
                .unwrap()
                .is_none()
        );
    }

    /// #105: the guard is checked again before step commits: a folder that grew past
    /// the limit since its baseline says so; a task worktree never does.
    #[tokio::test]
    async fn a_folder_that_outgrows_the_guard_says_so() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("notes.txt"), "one\n").unwrap();
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t10.git");
        let Tracked::Shadow(wt) = track_with(&base, folder.path(), &git_dir, "openchef/t10", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        let cancel = CancellationToken::new();
        assert_eq!(wt.outgrown(&cancel).await.unwrap(), None);
        let big = std::fs::File::create(folder.path().join("download.iso")).unwrap();
        big.set_len(super::MAX_BYTES).unwrap();
        drop(big);
        let why = wt.outgrown(&cancel).await.unwrap().unwrap();
        assert!(why.contains("1 GiB"), "tracked and new bytes add up: {why}");
        cancel.cancel();
        assert!(matches!(
            wt.outgrown(&cancel).await,
            Err(crate::Error::Cancelled)
        ));
    }

    /// #105: a `.gitignore` that hides itself (and what the task adds) is still a
    /// change: listed, shown with a note in the diff, and removed by a restore together
    /// with the files it hid. The folder's own self-ignoring `.gitignore` is part of the
    /// baseline and stays.
    #[tokio::test]
    async fn ignore_rules_are_reviewed_and_undone() {
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let f = folder.path();
        std::fs::write(f.join("notes.txt"), "one\n").unwrap();
        std::fs::create_dir(f.join("cache")).unwrap();
        std::fs::write(f.join("cache/.gitignore"), "*\n").unwrap();
        std::fs::write(f.join("cache/data.bin"), "user's\n").unwrap();
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t11.git");
        let Tracked::Shadow(wt) = track_with(&base, f, &git_dir, "openchef/t11", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        let baseline = wt.head().await.unwrap();
        assert!(
            wt.changed().await.unwrap().is_empty(),
            "the folder's own ignore file is in the baseline"
        );

        std::fs::write(f.join(".gitignore"), "*\n").unwrap();
        std::fs::write(f.join("hidden.txt"), "agent\n").unwrap();
        assert_eq!(wt.changed().await.unwrap(), [".gitignore"]);
        let diff = wt.diff(10_000).await.unwrap();
        assert!(diff.starts_with(crate::worktree::IGNORE_NOTE), "{diff}");
        assert!(diff.contains("+*"), "{diff}");

        wt.restore(&baseline).await.unwrap();
        assert!(
            !f.join(".gitignore").exists(),
            "the task's ignore file goes"
        );
        assert!(!f.join("hidden.txt").exists(), "and what it hid");
        assert!(
            f.join("cache/.gitignore").exists(),
            "the folder's own stays"
        );
        assert!(
            f.join("cache/data.bin").exists(),
            "ignored files are left alone"
        );
        assert!(f.join("notes.txt").exists());
    }

    /// #105: undo gives back the permissions the baseline found (git keeps only the
    /// executable bit): a private file stays private.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_restore_gives_back_modes() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let f = folder.path();
        for (name, m) in [
            ("secret.txt", 0o600),
            ("gone.txt", 0o640),
            ("run.sh", 0o750),
        ] {
            std::fs::write(f.join(name), "x\n").unwrap();
            std::fs::set_permissions(f.join(name), std::fs::Permissions::from_mode(m)).unwrap();
        }
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t12.git");
        let Tracked::Shadow(wt) = track_with(&base, f, &git_dir, "openchef/t12", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        let baseline = wt.head().await.unwrap();
        std::fs::set_permissions(f.join("secret.txt"), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        std::fs::write(f.join("secret.txt"), "changed\n").unwrap();
        std::fs::remove_file(f.join("gone.txt")).unwrap();
        std::fs::set_permissions(f.join("run.sh"), std::fs::Permissions::from_mode(0o700)).unwrap();
        wt.restore(&baseline).await.unwrap();
        assert_eq!(std::fs::read(f.join("secret.txt")).unwrap(), b"x\n");
        assert_eq!(mode(&f.join("secret.txt")), 0o600);
        assert_eq!(mode(&f.join("gone.txt")), 0o640, "a recreated file too");
        assert_eq!(mode(&f.join("run.sh")), 0o750);
    }

    /// #105: undo gives back the read-only attribute the baseline found (Windows keeps
    /// no mode bits).
    #[cfg(windows)]
    #[tokio::test]
    async fn a_restore_gives_back_read_only() {
        let readonly = |p: &Path| std::fs::metadata(p).unwrap().permissions().readonly();
        let set = |p: &Path, on: bool| {
            let mut perms = std::fs::metadata(p).unwrap().permissions();
            perms.set_readonly(on);
            std::fs::set_permissions(p, perms).unwrap();
        };
        let home = tempfile::tempdir().unwrap();
        let base = env(home.path());
        let folder = tempfile::tempdir().unwrap();
        let f = folder.path();
        std::fs::write(f.join("locked.txt"), "x\n").unwrap();
        std::fs::write(f.join("gone.txt"), "x\n").unwrap();
        set(&f.join("locked.txt"), true);
        set(&f.join("gone.txt"), true);
        let shadows = tempfile::tempdir().unwrap();
        let git_dir = shadows.path().join("t13.git");
        let Tracked::Shadow(wt) = track_with(&base, f, &git_dir, "openchef/t13", None)
            .await
            .unwrap()
        else {
            panic!("a small folder is tracked");
        };
        let baseline = wt.head().await.unwrap();
        set(&f.join("locked.txt"), false);
        std::fs::write(f.join("locked.txt"), "changed\n").unwrap();
        set(&f.join("gone.txt"), false);
        std::fs::remove_file(f.join("gone.txt")).unwrap();
        wt.restore(&baseline).await.unwrap();
        assert_eq!(std::fs::read(f.join("locked.txt")).unwrap(), b"x\n");
        assert!(readonly(&f.join("locked.txt")));
        assert!(readonly(&f.join("gone.txt")), "a recreated file too");
        // Let the temporary directory remove its files.
        set(&f.join("locked.txt"), false);
        set(&f.join("gone.txt"), false);
    }
}
