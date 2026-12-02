//! The size guard of shadow tracking (D-049, #105): how much a folder would put in its
//! shadow. git lists the files and a blocking thread stats them as they come, so a
//! huge folder stops the count as soon as a limit is passed, and a cancelled caller
//! stops it at the next file.

use std::io::{BufReader, Read as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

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

/// Counts what `wt`'s shadow would track, on a blocking thread.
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
    let cmd = wt.git.blocking(&wt.path, &args);
    let folder = wt.path.clone();
    let stop = cancel.clone();
    let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
    let scan = tokio::task::spawn_blocking(move || scan(cmd, &args, &folder, scope, &stop));
    tokio::select! {
        biased;
        // The thread sees the same token at its next file and stops git itself.
        () = cancel.cancelled() => Err(Error::Cancelled),
        done = scan => done.map_err(|e| Error::io("count the folder's files", std::io::Error::other(e)))?,
    }
}

/// Runs `cmd` (a `git ls-files -z`) and counts its output; git is stopped as soon as
/// the answer is known.
fn scan(
    mut cmd: std::process::Command,
    args: &[String],
    folder: &Path,
    scope: Scope,
    stop: &CancellationToken,
) -> Result<Size, Error> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(crate::git::spawn_failed)?;
    let (Some(out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        // Both were asked for as pipes; this does not happen. The child is reaped below.
        drop(child.kill());
        drop(child.wait());
        return Err(Error::Invalid("git's output could not be read".into()));
    };
    // Drained on its own thread: a git warning per unreadable directory must never
    // fill the pipe and stop git while the count waits on stdout.
    let drain = std::thread::spawn(move || {
        let mut text = Vec::new();
        // What git said is only for an error message; a read failure loses only that.
        drop(err.read_to_end(&mut text));
        text
    });
    let found = count(BufReader::new(out), folder, scope, stop);
    if !matches!(found, Ok(Size::Fits)) {
        // The answer is known (or the caller left): git has nothing more to say. It may
        // have finished already, which is fine.
        drop(child.kill());
    }
    let status = child.wait().map_err(|e| Error::io("wait for git", e))?;
    let stderr = drain.join().unwrap_or_default();
    let found = found?;
    if found == Size::Fits && !status.success() {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        return Err(crate::git::failed(&args, status, &stderr));
    }
    Ok(found)
}

/// Counts files and bytes from git's NUL-separated list until a limit is passed.
fn count(
    list: impl std::io::BufRead,
    folder: &Path,
    scope: Scope,
    stop: &CancellationToken,
) -> Result<Size, Error> {
    let (mut files, mut bytes) = (0_usize, 0_u64);
    for entry in list.split(0) {
        if stop.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let entry = entry.map_err(|e| Error::io("read git's file list", e))?;
        if entry.is_empty() {
            continue;
        }
        // git lists a repository it finds inside the work tree as a directory.
        if entry.ends_with(b"/") {
            match scope {
                Scope::Baseline => return Ok(Size::Repository(relative(&entry))),
                Scope::Everything => continue,
            }
        }
        files += 1;
        if files > MAX_FILES {
            return Ok(Size::TooBig(format!(
                "{} has more than {MAX_FILES} files to track",
                folder.display()
            )));
        }
        let p = folder.join(relative(&entry));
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

    use super::{Scope, Size, count};

    fn list(names: &[&str]) -> Vec<u8> {
        names
            .iter()
            .flat_map(|n| [n.as_bytes(), b"\0"].concat())
            .collect()
    }

    /// The count stops at the first file over the limit, without reading the rest.
    #[test]
    fn the_count_stops_early() {
        let dir = tempfile::tempdir().unwrap();
        let names: Vec<String> = (0..=super::MAX_FILES + 5)
            .map(|i| format!("f{i}"))
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let bytes = list(&refs);
        let mut reader = std::io::Cursor::new(bytes);
        let got = count(
            &mut reader,
            dir.path(),
            Scope::Everything,
            &CancellationToken::new(),
        );
        assert!(matches!(got, Ok(Size::TooBig(ref why)) if why.contains("files")));
        let read = usize::try_from(reader.position()).unwrap();
        assert!(
            read < reader.get_ref().len(),
            "the rest of the list was left unread"
        );
    }

    /// A cancelled count stops at the next file.
    #[test]
    fn a_cancelled_count_stops() {
        let stop = CancellationToken::new();
        stop.cancel();
        let got = count(
            std::io::Cursor::new(list(&["a", "b"])),
            Path::new("/nowhere"),
            Scope::Everything,
            &stop,
        );
        assert!(matches!(got, Err(crate::Error::Cancelled)), "{got:?}");
    }

    /// A repository inside ends a baseline scan, and is skipped before a step commit.
    #[test]
    fn repositories_inside_by_scope() {
        let dir = tempfile::tempdir().unwrap();
        let entries = list(&["inner/", "a"]);
        let stop = CancellationToken::new();
        let at_baseline = count(
            std::io::Cursor::new(&entries),
            dir.path(),
            Scope::Baseline,
            &stop,
        );
        assert_eq!(at_baseline.unwrap(), Size::Repository("inner".into()));
        let at_step = count(
            std::io::Cursor::new(&entries),
            dir.path(),
            Scope::Everything,
            &stop,
        );
        assert_eq!(at_step.unwrap(), Size::Fits);
    }
}
