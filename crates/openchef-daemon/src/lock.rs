//! The single-instance lock (`~/.openchef/daemon.lock`, §5.3 step 1).

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::Path;

use crate::Error;

/// An OS file lock, so the kernel releases it when the daemon dies, however it dies.
#[derive(Debug)]
pub struct Lock {
    file: Option<File>,
}

impl Lock {
    /// Takes the lock at `path` without waiting.
    ///
    /// # Errors
    ///
    /// [`Error::Running`] when another daemon holds it; I/O failures.
    pub fn acquire(path: &Path) -> Result<Self, Error> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| Error::io(format!("create {}", dir.display()), e))?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|e| Error::io("open lock", e))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(Error::Running),
            Err(TryLockError::Error(e)) => return Err(Error::io("lock", e)),
        }
        // The pid is informational (diagnostics); the lock itself is the authority.
        let wrote = file
            .set_len(0)
            .and_then(|()| file.seek(SeekFrom::Start(0)))
            .and_then(|_| writeln!(file, "{}", std::process::id()));
        drop(wrote);
        Ok(Self { file: Some(file) })
    }

    /// The pid the daemon holding the lock at `path` wrote into it, or `None` when no
    /// daemon holds the lock: a pid left in a free lock file may belong to any process
    /// by now, so it is never returned (#137).
    ///
    /// # Errors
    ///
    /// I/O failures, and a held lock whose pid cannot be read: Windows keeps the whole
    /// file locked while the daemon runs.
    pub fn holder(path: &Path) -> Result<Option<u32>, Error> {
        let file = match OpenOptions::new().read(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(Error::io(format!("open {}", path.display()), e)),
        };
        match file.try_lock() {
            Ok(()) => {
                file.unlock().map_err(|e| Error::io("unlock", e))?;
                return Ok(None);
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(e)) => return Err(Error::io("lock", e)),
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::io(format!("read {}", path.display()), e))?;
        text.trim().parse().map(Some).map_err(|e| {
            Error::io(
                format!("read the pid in {}", path.display()),
                std::io::Error::new(std::io::ErrorKind::InvalidData, e),
            )
        })
    }

    /// Drops the lock. Idempotent.
    ///
    /// # Errors
    ///
    /// When the OS refuses to unlock.
    pub fn release(&mut self) -> Result<(), Error> {
        match self.file.take() {
            Some(f) => f.unlock().map_err(|e| Error::io("unlock", e)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::Lock;

    /// #137: only a held lock names its daemon; a free one names nobody.
    #[test]
    fn only_a_held_lock_names_its_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.lock");
        assert_eq!(Lock::holder(&path).unwrap(), None, "no lock file");
        let mut lock = Lock::acquire(&path).unwrap();
        let held = Lock::holder(&path);
        #[cfg(unix)]
        assert_eq!(held.unwrap(), Some(std::process::id()));
        #[cfg(windows)]
        assert!(held.is_err(), "Windows keeps a held lock file unreadable");
        lock.release().unwrap();
        assert_eq!(
            Lock::holder(&path).unwrap(),
            None,
            "a free lock names nobody"
        );
    }
}
