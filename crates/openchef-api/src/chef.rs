//! `chef/*` (R7.C1, D-046): the supervising agent's state, and turning it on or off for
//! the daemon's life.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Chef's state.
pub const METHOD_CHEF_STATUS: &str = "chef/status";
/// Turns Chef on or off until the daemon restarts.
pub const METHOD_CHEF_SET: &str = "chef/set";

/// Chef as `chef status` and the TUI show it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefWire {
    /// Chef runs.
    pub enabled: bool,
    /// `off`, `idle`, `thinking`, or why Chef cannot work.
    pub state: String,
    /// The agent of the current session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Its model, as configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Its effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Its pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    /// Turns since the daemon started.
    pub turns: u32,
    /// Sessions replaced because the context filled up.
    pub rotations: u32,
    /// Chef's last answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// What triggered the last digest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<String>,
}

/// `chef/set`'s parameters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefSetParams {
    /// On or off.
    pub on: bool,
}

impl Client {
    /// Chef's state.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn chef(&self) -> Result<ChefWire, Error> {
        self.call(METHOD_CHEF_STATUS, &serde_json::json!({})).await
    }

    /// Turns Chef on or off until the daemon restarts.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn set_chef(&self, on: bool) -> Result<ChefWire, Error> {
        self.call(METHOD_CHEF_SET, &ChefSetParams { on }).await
    }
}
