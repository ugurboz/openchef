//! `settings/*` (R6.7d, D-045): the `/model` matrix — the active effort profile, the
//! selection strategy and the model and effort pins per profile and runtime — read
//! with what the router would choose now, and changed for the daemon's life or also
//! written to `config.toml`.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// The matrix and a preview of every cell.
pub const METHOD_SETTINGS_GET: &str = "settings/get";
/// Replaces the matrix; `persist` also writes `config.toml`.
pub const METHOD_SETTINGS_SET: &str = "settings/set";

/// One pinned cell; absent parts are `auto`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinWire {
    /// `economy`, `balanced` or `quality`.
    pub column: String,
    /// `chef` or a runtime.
    pub target: String,
    /// The pinned model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The pinned effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// What a cell resolves to now: the configured agent the router would pick for a
/// normal-importance step of that runtime, and its effort.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewWire {
    /// The column.
    pub column: String,
    /// The row.
    pub target: String,
    /// The model, or empty for the CLI's default.
    #[serde(default)]
    pub model: String,
    /// The effort.
    #[serde(default)]
    pub effort: String,
}

/// `settings/get`'s result and `settings/set`'s answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsWire {
    /// One profile for every pool; `None` keeps each pool's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The implement phase's strategy override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// The pinned cells.
    #[serde(default)]
    pub pins: Vec<PinWire>,
    /// The rows: `chef`, then every configured runtime.
    #[serde(default)]
    pub targets: Vec<String>,
    /// The models a row may pin (from the configured agents), by row, in row order.
    #[serde(default)]
    pub models: Vec<Vec<String>>,
    /// Every cell's resolution now (read only; ignored by `settings/set`).
    #[serde(default)]
    pub preview: Vec<PreviewWire>,
}

/// `settings/set`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSettingsParams {
    /// The new matrix (`targets`, `models` and `preview` are ignored).
    pub settings: SettingsWire,
    /// Also write `config.toml` (its `[models]` tables; the rest is kept as it is).
    #[serde(default)]
    pub persist: bool,
}

impl Client {
    /// The matrix with a preview of every cell.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn settings(&self) -> Result<SettingsWire, Error> {
        self.call(METHOD_SETTINGS_GET, &serde_json::json!({})).await
    }

    /// Replaces the matrix.
    ///
    /// # Errors
    ///
    /// When the call fails or the daemon refuses a value.
    pub async fn set_settings(&self, p: &SetSettingsParams) -> Result<SettingsWire, Error> {
        self.call(METHOD_SETTINGS_SET, p).await
    }
}
