//! `clis/check` (#575): every agent CLI as the daemon finds it, in the environment its
//! agents start in, with each ACP agent's handshake: signed in or why not.

use serde::{Deserialize, Serialize};

use openchef_config::AcpAgent;
use openchef_config::RuntimeStatus;
use openchef_runtime::BoxFuture;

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
    #[must_use]
    pub fn clis_check_apart(&self) -> BoxFuture<'static, Result<ClisCheckWire, Error>> {
        let (peer, cancel) = (self.connection.peer.clone(), self.cancel.clone());
        Box::pin(async move {
            Ok(peer
                .call(METHOD_CLIS_CHECK, &serde_json::json!({}), &cancel)
                .await?)
        })
    }
}
