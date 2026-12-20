//! `clis/check` (#575): every agent CLI as the daemon finds it, in the environment its
//! agents start in, with each ACP agent's handshake: signed in or why not.

use serde::{Deserialize, Serialize};

use openchef_config::AcpAgent;
use openchef_config::RuntimeStatus;
use openchef_runtime::{BoxFuture, FailureKind};

use crate::{Client, Error};

/// Checks every agent CLI: [`ClisCheckWire`].
pub const METHOD_CLIS_CHECK: &str = "clis/check";

/// `clis/check`'s result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClisCheckWire {
    /// The CLIs OpenChef drives itself: Claude Code, Codex, Antigravity, OpenCode,
    /// Cursor CLI.
    pub native: Vec<RuntimeStatus>,
    /// The ACP agents of the registry installed here (D-095), each after its handshake.
    pub acp: Vec<AcpAgent>,
    /// The CLIs whose last turn failed for their account (#593, #594).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed: Vec<CliFailureWire>,
}

/// A turn that failed because the CLI's account cannot run it: the login no longer
/// works, or the plan lacks the model. Its check may still pass (the stored login, the
/// handshake), so it stands until a turn on the CLI works again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliFailureWire {
    /// The CLI: a runtime (`codex`) or an ACP agent's registry id (`qwen-code`).
    pub cli: String,
    /// The model the turn ran, `None` for the CLI's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// [`FailureKind::Auth`] or [`FailureKind::NotInPlan`].
    pub kind: FailureKind,
    /// The CLI's own words.
    pub message: String,
}

impl Client {
    /// Checks every agent CLI.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn clis_check(&self) -> Result<ClisCheckWire, Error> {
        self.call(METHOD_CLIS_CHECK, &serde_json::json!({})).await
    }

    /// [`Client::clis_check`], free of the client: the check takes a while, so a caller
    /// that sends its calls one by one runs it beside them (#581).
    pub fn clis_check_apart(&self) -> BoxFuture<'static, Result<ClisCheckWire, Error>> {
        let (peer, cancel) = (self.connection.peer.clone(), self.cancel.clone());
        Box::pin(async move {
            Ok(peer
                .call(METHOD_CLIS_CHECK, &serde_json::json!({}), &cancel)
                .await?)
        })
    }
}
