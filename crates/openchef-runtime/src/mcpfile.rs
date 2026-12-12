//! The MCP config file a CLI reads OpenChef's MCP server from. It holds a daemon token
//! (Chef's, or the task's ask-only one), so it is private to the session and removed
//! when the session ends.

use std::path::PathBuf;

use crate::{Error, SessionSpec};

/// The directory for the session's MCP config, which holds a daemon token (Chef's, or
/// the task's ask-only one), so only this session may read it. A confined CLI reads it
/// inside its sandbox: the sandbox's private `TMPDIR`. Otherwise OpenChef's private
/// session directory, beside the raw log; never the shared system temp directory.
pub(crate) fn mcp_dir(runtime: &'static str, spec: &SessionSpec) -> Result<PathBuf, Error> {
    let dir = if spec.confine.is_some() {
        spec.env
            .iter()
            .rev()
            .find(|(k, _)| k == "TMPDIR")
            .map(|(_, v)| PathBuf::from(v))
    } else {
        spec.log_path
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(std::path::Path::to_path_buf)
    };
    dir.ok_or_else(|| Error::Start {
        runtime,
        message: "no private directory for the MCP config (a log path, or TMPDIR when confined)"
            .to_owned(),
    })
}

/// The MCP config file: owner-only on Unix, removed when the session ends.
pub(crate) struct McpFile(PathBuf);

impl McpFile {
    pub(crate) fn write(
        runtime: &'static str,
        path: PathBuf,
        content: &str,
    ) -> Result<Self, Error> {
        let fail = |e: std::io::Error| Error::Start {
            runtime,
            message: format!("write {}: {e}", path.display()),
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(fail)?;
        }
        // A file left by a crashed run of the same session may have other permissions:
        // replace it rather than reuse it.
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(fail(e)),
            Ok(()) | Err(_) => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path).map_err(fail)?;
        std::io::Write::write_all(&mut file, content.as_bytes()).map_err(fail)?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }

    /// Removes the file now, to report a failure; `Drop` then finds nothing to do.
    pub(crate) fn remove(self) -> std::io::Result<()> {
        std::fs::remove_file(&self.0)
    }
}

impl Drop for McpFile {
    fn drop(&mut self) {
        // The actor ended without shutdown (a panic, a dropped runtime): there is no
        // one left to report to, and a missing file is the goal.
        std::fs::remove_file(&self.0).ok();
    }
}
