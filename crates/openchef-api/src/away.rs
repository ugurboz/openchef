//! `away/get` and `away/set` (D-079): the user's "I am away" switch.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Reads the away switch: [`AwayWire`].
pub const METHOD_AWAY_GET: &str = "away/get";
/// Sets the away switch ([`AwayWire`]) and returns it.
pub const METHOD_AWAY_SET: &str = "away/set";

/// The away switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwayWire {
    /// The user is away: nothing asks them. Chef decides (D-136), what stays theirs is
    /// refused, questions are answered "the user is away".
    pub on: bool,
    /// New tasks start in the OS sandbox while away.
    pub sandbox: bool,
}

impl Client {
    /// The away switch now.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn away(&self) -> Result<AwayWire, Error> {
        self.call(METHOD_AWAY_GET, &serde_json::json!({})).await
    }

    /// Sets the away switch.
    ///
    /// # Errors
    ///
    /// When the call fails or the daemon cannot keep the switch.
    pub async fn set_away(&self, away: AwayWire) -> Result<AwayWire, Error> {
        self.call(METHOD_AWAY_SET, &away).await
    }
}
