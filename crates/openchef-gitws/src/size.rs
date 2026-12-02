//! The size guard of shadow tracking (D-049, #105): how much a folder would put in its
//! shadow. git lists the files, and the list stops as soon as it holds more files than
//! the limit; a blocking thread then stats them and stops at the first byte past the
//! limit. A cancelled caller kills git at once, and the thread stops at its next file.

use std::path::{Path, PathBuf};

use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Child;
use tokio_util::sync::CancellationToken;

use crate::shadow::{MAX_BYTES, MAX_FILES, relative};
use crate::{Error, Worktree};

/// Which files a scan counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Before the baseline: every file the shadow would track; a git repository inside
    /// the folder ends the scan.
    Baseline,
    /// Before a step commit: what the shadow tracks and every new file it would add.
    /// The guard is about bytes, so a repository inside is not counted.
    Everything,
}

/// What a scan found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Size {
    /// Within the limits.
    Fits,
    /// Over a limit; why, for the user.
    TooBig(String),
    /// A git repository inside the folder, relative to it ([`Scope::Baseline`] only).
    Repository(PathBuf),
}

/// Counts what `wt`'s shadow would track. git runs as a child that is killed when
/// `cancel` fires or the answer is known; the stats run on a blocking thread, so no
/// runtime worker waits on the file system.
///
/// # Errors
///
/// [`Error::Cancelled`] when `cancel` fires; git and file system failures.
pub(crate) async fn measure(
    wt: &Worktree,
    scope: Scope,
    cancel: &CancellationToken,
) -> Result<Size, Error> {
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z"];
    if scope == Scope::Everything {
        args.push("--cached");
    }
    // Dropped on every early return below, which kills git (`kill_on_drop`).
    let mut child = wt
        .git
        .command(&wt.path, &args)
        .spawn()
        .map_err(crate::git::spawn_failed)?;
    let names = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(Error::Cancelled),
        listed = list(&mut child, &args, &wt.path, scope) => match listed? {
            Listed::Names(names) => names,
            Listed::Known(size) => return Ok(size),
        },
    };
    let (folder, stop) = (wt.path.clone(), cancel.clone());
    let weighed = tokio::task::spawn_blocking(move || weigh(&names, &folder, &stop));
    tokio::select! {
        biased;
        // The thread sees the same token before its next stat and ends there.
        () = cancel.cancelled() => Err(Error::Cancelled),
        done = weighed => done.map_err(|e| Error::io("count the folder's bytes", std::io::Error::other(e)))?,
    }
}

/// git's file list, or the answer when the list alone gives it.
enum Listed {
    /// Every file git listed, within [`MAX_FILES`]; git has exited successfully.
    Names(Vec<Vec<u8>>),
    /// Too many files, or a repository inside: git may still be running.
    Known(Size),
}

/// Reads `child`'s NUL-separated list (a `git ls-files -z` run with `args`) until it
/// ends or gives the answer.
async fn list(
    child: &mut Child,
    args: &[&str],
    folder: &Path,
    scope: Scope,
) -> Result<Listed, Error> {
    let (Some(out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(Error::Invalid("git's output could not be read".into()));
    };
    // Drained on its own: a warning per unreadable directory must never fill the pipe
    // and stop git while the list waits on stdout. It ends when git does.
    let said = tokio::spawn(async move {
        let mut text = Vec::new();
        // What git said is only for an error message; a read failure loses only that.
        drop(err.read_to_end(&mut text).await);
        text
    });
    let mut entries = BufReader::new(out).split(0);
    let mut names = Vec::new();
    while let Some(entry) = entries
        .next_segment()
        .await
        .map_err(|e| Error::io("read git's file list", e))?
    {
        if let Some(size) = add(&mut names, entry, folder, scope) {
            return Ok(Listed::Known(size));
        }
    }
    let status = child
        .wait()
        .await
        .map_err(|e| Error::io("wait for git", e))?;
    let said = said.await.unwrap_or_default();
    if !status.success() {
        return Err(crate::git::failed(args, status, &said));
    }
    Ok(Listed::Names(names))
}

/// Adds one entry of git's list to `names`; the answer when the entry gives it.
fn add(names: &mut Vec<Vec<u8>>, entry: Vec<u8>, folder: &Path, scope: Scope) -> Option<Size> {
    if entry.is_empty() {
        return None;
    }
    // git lists a repository it finds inside the work tree as a directory.
    if entry.ends_with(b"/") {
        return match scope {
            Scope::Baseline => Some(Size::Repository(relative(&entry))),
            Scope::Everything => None,
        };
    }
    if names.len() >= MAX_FILES {
        return Some(Size::TooBig(format!(
            "{} has more than {MAX_FILES} files to track",
            folder.display()
        )));
    }
    names.push(entry);
    None
}

/// Adds up the sizes of `names` (relative to `folder`) until the total passes
/// [`MAX_BYTES`].
fn weigh(names: &[Vec<u8>], folder: &Path, stop: &CancellationToken) -> Result<Size, Error> {
    let mut bytes = 0_u64;
    for name in names {
        if stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let p = folder.join(relative(name));
        let len = match std::fs::symlink_metadata(&p) {
            Ok(m) => m.len(),
            // Gone since git listed it (or a tracked file deleted): nothing to store.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => return Err(Error::io(format!("stat {}", p.display()), err)),
        };
        bytes = bytes.saturating_add(len);
        if bytes > MAX_BYTES {
            return Ok(Size::TooBig(format!(
                "{} holds more than 1 GiB to track",
                folder.display()
            )));
        }
    }
    Ok(Size::Fits)
}

impl Worktree {
    /// For a shadow-tracked folder: why it has grown too big to commit — more than
    /// [`MAX_FILES`] files or [`MAX_BYTES`] to track, counting what the shadow tracks and
    /// every new file — or `None`. Checked before each step commit, so a download into
    /// the folder is never hashed into the shadow (#105). Always `None` for a task
    /// worktree.
    ///
    /// # Errors
    ///
    /// [`Error::Cancelled`] when `cancel` fires; git and file system failures.
    pub async fn outgrown(&self, cancel: &CancellationToken) -> Result<Option<String>, Error> {
        if !self.in_place {
            return Ok(None);
        }
        Ok(match measure(self, Scope::Everything, cancel).await? {
            Size::TooBig(why) => Some(why),
            Size::Fits | Size::Repository(_) => None,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use std::path::Path;

    use tokio_util::sync::CancellationToken;

    use super::{Scope, Size, add, weigh};

    /// The list stops at the first file over the limit, before any file is looked at.
    #[test]
    fn the_count_stops_early() {
        let folder = Path::new("/nowhere");
        let mut names = Vec::new();
        for i in 0..super::MAX_FILES {
            let entry = format!("f{i}").into_bytes();
            assert_eq!(add(&mut names, entry, folder, Scope::Everything), None);
        }
        let over = add(&mut names, b"one-more".to_vec(), folder, Scope::Everything);
        assert!(matches!(over, Some(Size::TooBig(ref why)) if why.contains("files")));
        assert_eq!(names.len(), super::MAX_FILES);
    }

    /// A cancelled count stops at the next file.
    #[test]
    fn a_cancelled_count_stops() {
        let stop = CancellationToken::new();
        stop.cancel();
        let got = weigh(&[b"a".to_vec()], Path::new("/nowhere"), &stop);
        assert!(matches!(got, Err(crate::Error::Cancelled)), "{got:?}");
    }

    /// A repository inside ends a baseline scan, and is skipped before a step commit.
    #[test]
    fn repositories_inside_by_scope() {
        let folder = Path::new("/nowhere");
        let mut names = Vec::new();
        assert_eq!(
            add(&mut names, b"inner/".to_vec(), folder, Scope::Baseline),
            Some(Size::Repository("inner".into()))
        );
        assert_eq!(
            add(&mut names, b"inner/".to_vec(), folder, Scope::Everything),
            None
        );
        assert_eq!(names, Vec::<Vec<u8>>::new(), "nothing listed");
    }

    /// The listed files' bytes add up; a file gone since counts nothing.
    #[test]
    fn the_weight_adds_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "abc").unwrap();
        let names = [b"a".to_vec(), b"gone".to_vec()];
        let got = weigh(&names, dir.path(), &CancellationToken::new());
        assert_eq!(got.unwrap(), Size::Fits);
    }
}
