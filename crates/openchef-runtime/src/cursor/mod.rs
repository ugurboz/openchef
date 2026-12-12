//! Cursor's CLI over the Agent Client Protocol (`cursor-agent agent stdio`, D-091): its
//! options and environment. The session itself is the shared ACP one
//! ([`crate::acp`]).
//!
//! The CLI starts every command as its own child, so OpenChef's sandbox covers them;
//! its own sandbox stays off (it is Seatbelt too, which cannot nest). An agent session
//! starts in Cursor's ask mode: read-only tools and commands run, every other one asks
//! OpenChef. Project MCP servers, hooks and skills wait for folder trust, which
//! OpenChef never grants and the sandbox keeps the agent from writing.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::acp::{AcpSession, Cli};
use crate::{Error, Runtime, SessionRef, SessionSpec};

/// The runtime identifier.
pub const NAME: &str = "cursor";

/// How to run Cursor's CLI.
#[derive(Debug, Clone)]
pub struct CursorOptions {
    /// The executable (default `cursor-agent`, resolved through `PATH`).
    pub binary: PathBuf,
    /// Arguments that start the ACP server (default `["agent", "stdio"]`).
    pub args: Vec<String>,
    /// Reported to the CLI in `initialize`.
    pub client_version: String,
    /// D-016: how long an interrupt waits for `cancelled`.
    pub interrupt_wait: Duration,
    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub close_wait: Duration,
}

impl Default for CursorOptions {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("cursor-agent"),
            args: vec!["agent".to_owned(), "stdio".to_owned()],
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            interrupt_wait: Duration::from_secs(10),
            close_wait: Duration::from_secs(3),
        }
    }
}

/// A Cursor session: the shared ACP session.
pub type CursorSession = AcpSession;

/// Cursor's CLI as a [`Runtime`].
#[derive(Debug, Clone)]
pub struct CursorRuntime {
    cli: Arc<Cli>,
}

impl Default for CursorRuntime {
    fn default() -> Self {
        Self::new(CursorOptions::default())
    }
}

impl CursorRuntime {
    /// A runtime with these options.
    #[must_use]
    pub fn new(options: CursorOptions) -> Self {
        Self {
            cli: Arc::new(Cli::Cursor(options)),
        }
    }

    async fn begin(&self, spec: SessionSpec, id: Option<String>) -> Result<AcpSession, Error> {
        if spec.dir.as_os_str().is_empty() {
            return Err(start_error("the session needs a working directory"));
        }
        AcpSession::begin(Arc::clone(&self.cli), spec, id).await
    }
}

fn start_error(message: impl Into<String>) -> Error {
    Error::Start {
        runtime: NAME,
        message: message.into(),
    }
}

impl Runtime for CursorRuntime {
    type Session = AcpSession;

    fn name(&self) -> &'static str {
        NAME
    }

    /// Starts a new ACP session.
    async fn open(&self, spec: SessionSpec) -> Result<AcpSession, Error> {
        self.begin(spec, None).await
    }

    /// Loads a session in a new process (`session/load`).
    async fn resume(&self, session: SessionRef, spec: SessionSpec) -> Result<AcpSession, Error> {
        if session.runtime != NAME || session.id.is_empty() {
            return Err(start_error(format!("cannot resume {session:?}")));
        }
        self.begin(spec, Some(session.id)).await
    }
}

/// The variables the CLI starts with: no self-update in the middle of a task.
pub(crate) fn env() -> Vec<(String, String)> {
    vec![("GROK_DISABLE_AUTOUPDATER".to_owned(), "1".to_owned())]
}

#[cfg(test)]
mod tests {
    use super::{CursorOptions, CursorRuntime, NAME, env};
    use crate::Runtime as _;

    #[test]
    fn defaults() {
        let o = CursorOptions::default();
        assert_eq!(
            (o.binary.to_str(), o.args.as_slice()),
            (
                Some("cursor-agent"),
                &["agent".to_owned(), "stdio".to_owned()][..]
            )
        );
        assert_eq!(CursorRuntime::default().name(), NAME);
        assert_eq!(
            env(),
            [("GROK_DISABLE_AUTOUPDATER".to_owned(), "1".to_owned())]
        );
    }
}
