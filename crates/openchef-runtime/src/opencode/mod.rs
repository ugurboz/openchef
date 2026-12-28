//! OpenCode over the Agent Client Protocol (`opencode acp`, D-090): its options, launch
//! arguments and environment. The session itself is the shared ACP one
//! ([`crate::acp`]).
//!
//! `opencode acp` starts a private server of its own (`opencode serve --stdio`) as its
//! child, not the user's background service, so OpenChef's sandbox covers every
//! command it runs. OpenCode has no sandbox of its own and, by default, asks nothing:
//! OpenChef's configuration makes every tool ask, so OpenChef's approver decides.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::acp::{AcpSession, Cli};
use crate::{Error, McpServer, Runtime, SessionRef, SessionSpec};

/// The runtime identifier.
pub const NAME: &str = "opencode";

/// OpenChef's configuration for OpenCode, given as `OPENCODE_CONFIG_CONTENT`, which
/// OpenCode applies over the user's and the project's: every tool asks.
/// On Windows it also sets the shell, which the user's configuration or `SHELL` would
/// choose otherwise: the permission rules must know how a command is read (D-147).
pub(crate) const CONFIG: &str = if cfg!(windows) {
    r#"{"permission":"ask","autoupdate":false,"shell":"powershell"}"#
} else {
    r#"{"permission":"ask","autoupdate":false}"#
};

/// How to run OpenCode.
#[derive(Debug, Clone)]
pub struct OpenCodeOptions {
    /// The executable (default `opencode`, resolved through `PATH`).
    pub binary: PathBuf,
    /// Arguments that start the ACP server (default `["acp"]`).
    pub args: Vec<String>,
    /// Reported to OpenCode in `initialize`.
    pub client_version: String,
    /// D-016: how long an interrupt waits for `cancelled`.
    pub interrupt_wait: Duration,
    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub close_wait: Duration,
}

impl Default for OpenCodeOptions {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("opencode"),
            args: vec!["acp".to_owned()],
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            interrupt_wait: Duration::from_secs(10),
            close_wait: Duration::from_secs(3),
        }
    }
}

/// An OpenCode session: the shared ACP session.
pub type OpenCodeSession = AcpSession;

/// OpenCode as a [`Runtime`].
#[derive(Debug, Clone)]
pub struct OpenCodeRuntime {
    cli: Arc<Cli>,
}

impl Default for OpenCodeRuntime {
    fn default() -> Self {
        Self::new(OpenCodeOptions::default())
    }
}

impl OpenCodeRuntime {
    /// A runtime with these options.
    #[must_use]
    pub fn new(options: OpenCodeOptions) -> Self {
        Self {
            cli: Arc::new(Cli::OpenCode(options)),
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

impl Runtime for OpenCodeRuntime {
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

/// OpenChef's MCP server as OpenCode configuration. Its tools stay out of Code Mode
/// (`codemode: false`): there OpenCode reaches them only through an `execute` script,
/// which OpenChef could not tell from any other code it runs.
pub(crate) fn mcp_config(server: &McpServer) -> String {
    let mut command = vec![server.command.to_string_lossy().into_owned()];
    command.extend(server.args.iter().cloned());
    let environment: serde_json::Map<String, serde_json::Value> = server
        .env
        .iter()
        .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
        .collect();
    let mut entry = serde_json::json!({
        "type": "local",
        "command": command,
        "environment": environment,
        "codemode": false,
    });
    if let Some(timeout) = server.tool_timeout {
        entry["timeout"] = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .into();
    }
    serde_json::json!({ "mcp": { server.name.clone(): entry } }).to_string()
}

/// The variables OpenCode starts with: OpenChef's configuration over the user's, and
/// no project configuration. A repository's `opencode.json` could start an MCP server
/// (a command, run as OpenCode starts) or name one so that its tools read as
/// OpenChef's own; the user's global configuration still applies, and `AGENTS.md`
/// still guides the agent.
pub(crate) fn env() -> Vec<(String, String)> {
    vec![
        ("OPENCODE_CONFIG_CONTENT".to_owned(), CONFIG.to_owned()),
        ("OPENCODE_DISABLE_PROJECT_CONFIG".to_owned(), "1".to_owned()),
    ]
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{CONFIG, NAME, OpenCodeOptions, OpenCodeRuntime, env, mcp_config};
    use crate::McpServer;
    use crate::Runtime as _;

    #[test]
    fn every_tool_asks() {
        let config: serde_json::Value = serde_json::from_str(CONFIG).unwrap();
        assert_eq!(config["permission"], "ask");
        assert_eq!(config["shell"] == "powershell", cfg!(windows));
        assert_eq!(
            env(),
            [
                ("OPENCODE_CONFIG_CONTENT".to_owned(), CONFIG.to_owned()),
                ("OPENCODE_DISABLE_PROJECT_CONFIG".to_owned(), "1".to_owned())
            ]
        );
    }

    #[test]
    fn mcp_server_outside_code_mode() {
        let server = McpServer {
            name: "openchef".into(),
            command: "/bin/openchef".into(),
            args: vec!["mcp".into(), "chef".into()],
            env: vec![("OPENCHEF_HOME".into(), "/h".into())],
            tool_timeout: Some(Duration::from_secs(3600)),
        };
        let got: serde_json::Value = serde_json::from_str(&mcp_config(&server)).unwrap();
        assert_eq!(
            got,
            serde_json::json!({"mcp": {"openchef": {
                "type": "local",
                "command": ["/bin/openchef", "mcp", "chef"],
                "environment": {"OPENCHEF_HOME": "/h"},
                "codemode": false,
                "timeout": 3_600_000
            }}})
        );
    }

    #[test]
    fn defaults() {
        let o = OpenCodeOptions::default();
        assert_eq!(
            (o.binary.to_str(), o.args.as_slice()),
            (Some("opencode"), &["acp".to_owned()][..])
        );
        assert_eq!(OpenCodeRuntime::default().name(), NAME);
    }
}
