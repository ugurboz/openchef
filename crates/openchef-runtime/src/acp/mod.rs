//! Drives an agent CLI over the Agent Client Protocol (ACP, JSON-RPC over stdio). The
//! session actor and the protocol are shared; what differs between the CLIs that speak
//! ACP (how each starts, where its settings live, which hints its failures get) is
//! `Cli`'s.

mod protocol;
#[cfg(test)]
mod replay_tests;
mod session;

use std::path::Path;
use std::time::Duration;

pub use session::AcpSession;

use tokio_util::sync::CancellationToken;

use crate::agy::{self, AgyOptions};
use crate::opencode::{self, OpenCodeOptions};
use crate::{Error, McpServer, Session, SessionRef, TurnEvents, TurnInput};

/// An agent CLI that speaks ACP, with its options.
#[derive(Debug, Clone)]
pub(crate) enum Cli {
    /// The Antigravity CLI (`agy acp`).
    Agy(AgyOptions),
    /// OpenCode (`opencode acp`, D-090).
    OpenCode(OpenCodeOptions),
}

impl Cli {
    /// The runtime identifier.
    pub(crate) const fn name(&self) -> &'static str {
        match self {
            Self::Agy(_) => agy::NAME,
            Self::OpenCode(_) => opencode::NAME,
        }
    }

    /// The executable.
    pub(crate) fn binary(&self) -> &Path {
        match self {
            Self::Agy(o) => &o.binary,
            Self::OpenCode(o) => &o.binary,
        }
    }

    /// The arguments that start the ACP server for a session, confined by OpenChef's
    /// sandbox or not.
    pub(crate) fn args(&self, confined: bool) -> Vec<String> {
        match self {
            Self::Agy(o) => agy::args(o, confined),
            // OpenCode has no sandbox of its own to switch off when confined.
            Self::OpenCode(o) => o.args.clone(),
        }
    }

    /// Reported to the CLI in `initialize`.
    pub(crate) fn client_version(&self) -> &str {
        match self {
            Self::Agy(o) => &o.client_version,
            Self::OpenCode(o) => &o.client_version,
        }
    }

    /// D-016: how long an interrupt waits for `cancelled`.
    pub(crate) const fn interrupt_wait(&self) -> Duration {
        match self {
            Self::Agy(o) => o.interrupt_wait,
            Self::OpenCode(o) => o.interrupt_wait,
        }
    }

    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub(crate) const fn close_wait(&self) -> Duration {
        match self {
            Self::Agy(o) => o.close_wait,
            Self::OpenCode(o) => o.close_wait,
        }
    }

    /// The session config option that sets the reasoning effort.
    pub(crate) const fn effort_option(&self) -> &'static str {
        match self {
            Self::Agy(_) => "thought_level",
            Self::OpenCode(_) => "effort",
        }
    }

    /// The session mode that does the work (not planning or asking).
    pub(crate) const fn work_mode(&self) -> &'static str {
        match self {
            Self::Agy(_) => "default",
            Self::OpenCode(_) => "build",
        }
    }

    /// The config file content that gives the CLI OpenChef's MCP server, for a CLI that
    /// reads it from a file rather than from `session/new`.
    pub(crate) fn mcp_config(&self, server: &McpServer) -> Option<String> {
        match self {
            Self::Agy(_) => None,
            Self::OpenCode(_) => Some(opencode::mcp_config(server)),
        }
    }

    /// The variable that names [`Cli::mcp_config`]'s file.
    pub(crate) const fn mcp_config_var(&self) -> &'static str {
        match self {
            Self::Agy(_) => "",
            Self::OpenCode(_) => "OPENCODE_CONFIG",
        }
    }

    /// Variables the CLI starts with, after the session's own.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        match self {
            Self::Agy(_) => Vec::new(),
            Self::OpenCode(_) => opencode::env(),
        }
    }

    /// The failure for an answer that says the account cannot be used yet, if `text`
    /// is one.
    pub(crate) fn account_problem(&self, text: &str) -> Option<String> {
        match self {
            Self::Agy(_) => agy::account_problem(text),
            Self::OpenCode(_) => None,
        }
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
