//! `sandbox/check` (D-067): whether this machine can run tasks in OpenChef's OS
//! sandbox, for `/sandbox` before it offers the switch.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Checks the sandbox here: [`SandboxCheckWire`].
pub const METHOD_SANDBOX_CHECK: &str = "sandbox/check";

/// `sandbox/check`'s result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxCheckWire {
    /// Sandboxed tasks can run here.
    pub supported: bool,
    /// Why not, or the mechanism when supported (`seatbelt: …`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Client {
    /// Whether this machine can sandbox tasks.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn sandbox_check(&self) -> Result<SandboxCheckWire, Error> {
        self.call(METHOD_SANDBOX_CHECK, &serde_json::json!({}))
            .await
    }
}
