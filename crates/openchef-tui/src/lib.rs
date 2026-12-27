//! Terminal user interface (ratatui), §12.2 and D-043: a client of the daemon that lists
//! the tasks and follows one live. Closing it never stops work (§3).

pub mod agents;
pub mod app;
pub mod approving;
pub mod away;
pub mod chat;
pub mod click;
pub mod clipboard;
pub mod clis;
pub mod debate;
pub mod decisions;
pub mod editor;
mod focus;
pub mod folders;
pub mod footer;
pub mod glyphs;
pub mod history;
pub mod icon;
pub mod input;
pub mod keys;
mod markdown;
pub mod memory;
pub mod menu;
mod page;
pub mod picker;
pub mod projects;
mod prompting;
pub mod quick;
pub mod report;
mod runtime;
pub mod sandbox;
pub mod settings;
pub mod side;
mod side_panel;
mod task_list;
pub mod transcript;
pub mod tree;
pub mod view;

pub use app::{App, Cmd, Focus, Link, Modal, Msg, NOT_STARTED, Opened, Options, Popup};
pub use runtime::{Connect, Control, Dial, Editor, Input, Start, TerminalGuard, run, session};

/// Why the TUI could not run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The terminal could not be set up or drawn on.
    #[error("tui: {0}")]
    Terminal(String),
}
