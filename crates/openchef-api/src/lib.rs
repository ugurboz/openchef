//! The daemon's JSON-RPC 2.0 interface (`docs/architecture.md` §12.3): method names,
//! parameter and result types, the socket transport and a client. Messages are
//! newline-delimited JSON over a local socket. The API is versioned ([`VERSION`]) and
//! internal in v1: documented, not promised stable.

mod approvals;
mod away;
mod chat;
mod chef;
mod client;
mod clis;
mod diff;
mod gc;
pub mod mcp;
mod memory;
mod plans;
mod projects;
mod quota;
mod report;
mod sandbox;
mod settings;
mod tasks;
pub mod transport;

use std::path::PathBuf;

pub use approvals::*;
pub use away::*;
pub use chat::*;
pub use chef::*;
pub use client::Client;
pub use clis::*;
pub use diff::*;
pub use gc::*;
pub use memory::*;
use openchef_runtime::linerpc::RpcError;
pub use plans::*;
pub use projects::*;
pub use quota::*;
pub use report::*;
pub use sandbox::*;
use serde::{Deserialize, Serialize};
pub use settings::*;
pub use tasks::*;
use time::OffsetDateTime;

/// The protocol version a client and the daemon must agree on.
pub const VERSION: &str = "openchef.v1";

/// Must be the first call on a connection.
pub const METHOD_INITIALIZE: &str = "initialize";
/// The daemon's status.
pub const METHOD_STATUS: &str = "daemon/status";
/// Asks the daemon to shut down (§5.4).
pub const METHOD_STOP: &str = "daemon/stop";

/// A call before `initialize`.
pub const CODE_NOT_INITIALIZED: i64 = -32002;
/// Client and daemon speak different protocol versions.
pub const CODE_VERSION_MISMATCH: i64 = -32003;
/// Parameters that do not decode.
pub const CODE_INVALID_PARAMS: i64 = -32602;
/// The connection's token is missing or wrong, or does not allow the call (D-048).
pub const CODE_UNAUTHORIZED: i64 = -32004;

/// The user's token, next to the socket, readable only by the user (D-048). The daemon
/// writes a new one at every start; agents' sandboxes and rules never read it.
pub const TOKEN_FILE: &str = "user.token";
/// The environment variable that hands `mcp ask-user` its task's ask-only token.
pub const ASK_TOKEN_ENV: &str = "OPENCHEF_ASK_TOKEN";

/// Opens a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeParams {
    /// [`VERSION`] as the client knows it.
    pub version: String,
    /// The caller, e.g. `openchef-cli 0.3.0`.
    pub client: String,
    /// What the connection may do: the user's token or a task's ask-only token
    /// (D-048). Without one the daemon refuses the connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Describes the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitializeResult {
    /// The protocol version.
    pub version: String,
    /// The daemon's build version.
    #[serde(rename = "daemonVersion")]
    pub daemon_version: String,
    /// The daemon's process id.
    pub pid: u32,
}

impl InitializeResult {
    /// Whether the daemon is of an earlier release than `version`: an update replaced the
    /// program while it ran (D-132). A version that is no release (tests) is never older.
    #[must_use]
    pub fn older_than(&self, version: &str) -> bool {
        let release = |v: &str| -> Option<Vec<u64>> {
            let (numbers, _) = v.split_once('-').unwrap_or((v, ""));
            numbers.split('.').map(|n| n.parse().ok()).collect()
        };
        match (release(&self.daemon_version), release(version)) {
            (Some(daemon), Some(own)) => daemon < own,
            (None, _) | (_, None) => false,
        }
    }
}

/// The result of `daemon/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The daemon's process id.
    pub pid: u32,
    /// The daemon's build version.
    #[serde(rename = "daemonVersion")]
    pub daemon_version: String,
    /// When it started.
    #[serde(rename = "startedAt", with = "time::serde::rfc3339")]
    pub started_at: OffsetDateTime,
    /// Its socket.
    pub socket: PathBuf,
    /// The OpenChef home it serves.
    pub home: PathBuf,
    /// Connected clients, this one included.
    pub connections: usize,
}

/// Why a client call failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No daemon is listening on the socket.
    #[error("the OpenChef daemon is not running (start it with: openchef daemon start)")]
    NotRunning,
    /// Client and daemon speak different protocol versions, typically after an upgrade
    /// with the old daemon still running.
    #[error("client and daemon versions differ ({0}); restart the daemon (openchef daemon stop)")]
    VersionMismatch(String),
    /// The daemon does not know this method: an update started a newer client while the old
    /// daemon still runs.
    #[error(
        "the running OpenChef service does not know {0:?}: it is most likely older than this \
         openchef; restart it (openchef daemon stop)"
    )]
    UnknownMethod(String),
    /// The call failed.
    #[error("api: {0}")]
    Rpc(#[from] openchef_runtime::linerpc::Error),
    /// The socket could not be used.
    #[error("api: {context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// The MCP server's input failed.
    #[error("api: mcp: {0}")]
    Mcp(String),
    /// The daemon refused the connection's token (D-048).
    #[error("{0}")]
    Unauthorized(String),
    /// A daemon answers on the socket but wrote no user token: it was started by an
    /// OpenChef from before tokens (R7.0), typically still running after an upgrade
    /// (#137).
    #[error(
        "the running daemon is from an older OpenChef (it wrote no {}); run `openchef daemon stop`",
        token.display()
    )]
    OldDaemon {
        /// The token file that is missing.
        token: std::path::PathBuf,
    },
    /// This platform has no daemon socket yet (Windows: R3.3).
    #[error("the daemon socket is not available on this platform yet")]
    Unsupported,
}

/// A JSON-RPC error with `code`.
#[must_use]
pub fn rpc_error(code: i64, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::{InitializeResult, Status};

    #[test]
    fn wire_names() {
        let s = Status {
            pid: 7,
            daemon_version: "0.1.0".into(),
            started_at: datetime!(2026-11-27 20:00 UTC),
            socket: "/h/daemon.sock".into(),
            home: "/h".into(),
            connections: 1,
        };
        let v = serde_json::to_value(&s).unwrap_or_default();
        assert_eq!(v["daemonVersion"], "0.1.0");
        assert_eq!(v["startedAt"], "2026-11-27T20:00:00Z");
        let back: Status = serde_json::from_value(v).unwrap_or_else(|_| s.clone());
        assert_eq!(back, s);
        let i: Result<InitializeResult, _> =
            serde_json::from_str(r#"{"version":"openchef.v1","daemonVersion":"x","pid":1}"#);
        assert!(i.is_ok());
    }

    #[test]
    fn an_older_daemon_is_known_by_its_release() {
        let older = |daemon: &str, own: &str| {
            let info = InitializeResult {
                version: "openchef.v1".into(),
                daemon_version: daemon.into(),
                pid: 1,
            };
            info.older_than(own)
        };
        assert!(older("0.1.0", "0.1.1") && older("0.1.9", "0.1.10") && older("0.9.9", "1.0.0"));
        assert!(!older("0.1.1", "0.1.1") && !older("0.2.0", "0.1.1"));
        assert!(
            !older("0.1.1-rc.1", "0.1.1"),
            "a rehearsal of the same release"
        );
        assert!(!older("test", "0.1.1") && !older("0.1.0", "test"));
    }
}
