//! Drives an agent CLI over the Agent Client Protocol (ACP, JSON-RPC over stdio). The
//! session actor and the protocol are shared; what differs between the CLIs that speak
//! ACP (how each starts, where its settings live, which hints its failures get) is
//! `Cli`'s.

mod probe;
pub(crate) mod protocol;
#[cfg(test)]
pub(crate) mod replay_tests;
mod session;

use std::path::Path;
use std::time::Duration;

pub use probe::{Probe, probe};
pub use session::AcpSession;

use tokio_util::sync::CancellationToken;

use crate::agy::{self, AgyOptions};
use crate::cursor::{self, CursorOptions};
use crate::generic::{self, GenericOptions};
use crate::opencode::{self, OpenCodeOptions};
use crate::winshell::WindowsShell;
use crate::{Error, FailureKind, McpServer, Session, SessionRef, TurnEvents, TurnInput};

/// An agent CLI that speaks ACP, with its options.
#[derive(Debug, Clone)]
pub(crate) enum Cli {
    /// The Antigravity CLI (`agy acp`).
    Agy(AgyOptions),
    /// OpenCode (`opencode acp`, D-090).
    OpenCode(OpenCodeOptions),
    /// Grok Build (`cursor-agent agent stdio`, D-091).
    Cursor(CursorOptions),
    /// Cursor CLI, the builds named by date (`cursor-agent acp`, D-107).
    CursorDated(CursorOptions),
    /// Any other agent of the ACP registry (D-095).
    Generic(GenericOptions),
}

impl Cli {
    /// The runtime identifier.
    pub(crate) const fn name(&self) -> &'static str {
        match self {
            Self::Agy(_) => agy::NAME,
            Self::OpenCode(_) => opencode::NAME,
            Self::Cursor(_) | Self::CursorDated(_) => cursor::NAME,
            Self::Generic(_) => generic::NAME,
        }
    }

    /// The executable.
    pub(crate) fn binary(&self) -> &Path {
        match self {
            Self::Agy(o) => &o.binary,
            Self::OpenCode(o) => &o.binary,
            Self::Cursor(o) | Self::CursorDated(o) => &o.binary,
            Self::Generic(o) => &o.binary,
        }
    }

    /// The arguments that start the ACP server for a session, confined by OpenChef's
    /// sandbox or not.
    pub(crate) fn args(&self, confined: bool) -> Vec<String> {
        match self {
            Self::Agy(o) => agy::args(o, confined),
            // OpenCode has no sandbox of its own to switch off when confined.
            Self::OpenCode(o) => o.args.clone(),
            // Its own sandbox is off by default and never turned on: OpenChef confines it.
            Self::Cursor(o) => o.args.clone(),
            Self::CursorDated(_) => cursor::CLI_ARGS.map(str::to_owned).to_vec(),
            // Its own sandbox, if any, is unknown: OpenChef confines it always.
            Self::Generic(o) => o.args.clone(),
        }
    }

    /// Reported to the CLI in `initialize`.
    pub(crate) fn client_version(&self) -> &str {
        match self {
            Self::Agy(o) => &o.client_version,
            Self::OpenCode(o) => &o.client_version,
            Self::Cursor(o) | Self::CursorDated(o) => &o.client_version,
            Self::Generic(o) => &o.client_version,
        }
    }

    /// D-016: how long an interrupt waits for `cancelled`.
    pub(crate) const fn interrupt_wait(&self) -> Duration {
        match self {
            Self::Agy(o) => o.interrupt_wait,
            Self::OpenCode(o) => o.interrupt_wait,
            Self::Cursor(o) | Self::CursorDated(o) => o.interrupt_wait,
            Self::Generic(o) => o.interrupt_wait,
        }
    }

    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub(crate) const fn close_wait(&self) -> Duration {
        match self {
            Self::Agy(o) => o.close_wait,
            Self::OpenCode(o) => o.close_wait,
            Self::Cursor(o) | Self::CursorDated(o) => o.close_wait,
            Self::Generic(o) => o.close_wait,
        }
    }

    /// The session config option that sets the reasoning effort.
    pub(crate) const fn effort_option(&self) -> &'static str {
        match self {
            Self::Agy(_) => "thought_level",
            Self::OpenCode(_) | Self::Cursor(_) | Self::CursorDated(_) | Self::Generic(_) => {
                "effort"
            }
        }
    }

    /// The session mode that does the work (not planning or asking).
    /// `None`: the CLI has no `mode` config option and starts in its working mode.
    pub(crate) const fn work_mode(&self) -> Option<&'static str> {
        match self {
            Self::Agy(_) => Some("default"),
            Self::OpenCode(_) => Some("build"),
            Self::CursorDated(_) => Some("agent"),
            Self::Cursor(_) | Self::Generic(_) => None,
        }
    }

    /// The config file content that gives the CLI OpenChef's MCP server, for a CLI that
    /// reads it from a file rather than from `session/new`.
    pub(crate) fn mcp_config(&self, server: &McpServer) -> Option<String> {
        match self {
            Self::Agy(_) | Self::Cursor(_) | Self::CursorDated(_) | Self::Generic(_) => None,
            Self::OpenCode(_) => Some(opencode::mcp_config(server)),
        }
    }

    /// The variable that names [`Cli::mcp_config`]'s file.
    pub(crate) const fn mcp_config_var(&self) -> &'static str {
        match self {
            Self::Agy(_) | Self::Cursor(_) | Self::CursorDated(_) | Self::Generic(_) => "",
            Self::OpenCode(_) => "OPENCODE_CONFIG",
        }
    }

    /// Variables the CLI starts with, after the session's own.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        match self {
            Self::Agy(_) | Self::CursorDated(_) | Self::Generic(_) => Vec::new(),
            Self::OpenCode(_) => opencode::env(),
            Self::Cursor(_) => cursor::env(),
        }
    }

    /// The failure for an answer that says the CLI cannot work, if `text` is one: agy's
    /// account needs a check (auth), Cursor's plan lacks the model.
    pub(crate) fn account_problem(&self, text: &str) -> Option<(FailureKind, String)> {
        match self {
            Self::Agy(_) => agy::account_problem(text).map(|m| (FailureKind::Auth, m)),
            Self::CursorDated(_) => {
                cursor::cli::account_problem(text).map(|m| (FailureKind::NotInPlan, m))
            }
            Self::OpenCode(_) | Self::Cursor(_) | Self::Generic(_) => None,
        }
    }

    /// The shell that runs the agent's commands on Windows (D-147).
    pub(crate) const fn shell(&self) -> WindowsShell {
        match self {
            // OpenCode's is set by `opencode::CONFIG`.
            Self::Agy(_) | Self::OpenCode(_) => WindowsShell::PowerShell,
            Self::Cursor(_) | Self::CursorDated(_) => WindowsShell::Unknown,
            Self::Generic(o) => o.shell,
        }
    }

    /// The failure for an answer that is only agy's note of an error in its session, also
    /// after the turn used tools.
    pub(crate) fn session_problem(&self, text: &str) -> Option<(FailureKind, String)> {
        match self {
            Self::Agy(_) => agy::session_problem(text).map(|m| (FailureKind::Crashed, m)),
            Self::CursorDated(_) | Self::OpenCode(_) | Self::Cursor(_) | Self::Generic(_) => None,
        }
    }

    /// Whether this is Cursor CLI, whose tool calls are read its own way (D-107).
    pub(crate) const fn is_cursor_cli(&self) -> bool {
        matches!(self, Self::CursorDated(_))
    }
}

impl Session for AcpSession {
    fn session_ref(&self) -> &SessionRef {
        AcpSession::session_ref(self)
    }

    async fn turn(
        &mut self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<TurnEvents, Error> {
        AcpSession::turn(self, input, cancel).await
    }

    async fn interrupt(&mut self) -> Result<(), Error> {
        AcpSession::interrupt(self).await
    }

    async fn close(self) -> Result<(), Error> {
        AcpSession::close(self).await
    }
}

fn start_error(runtime: &'static str, message: impl Into<String>) -> Error {
    Error::Start {
        runtime,
        message: message.into(),
    }
}
