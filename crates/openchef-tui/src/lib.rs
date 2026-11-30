//! Terminal user interface (ratatui), §12.2 and D-043: a client of the daemon that lists
//! the tasks and follows one live. Closing it never stops work (§3).

pub mod app;
mod runtime;
pub mod transcript;
pub mod view;

pub use app::{App, Cmd, Focus, Link, Msg, Opened};
pub use runtime::{Connect, Control, Input, TerminalGuard, run, session};

/// Why the TUI could not run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The terminal could not be set up or drawn on.
    #[error("tui: {0}")]
    Terminal(String),
}
