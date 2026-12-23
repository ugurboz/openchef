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
    /// What each row may pin besides `models` (#563), by row, in row order: the models
    /// its CLI lists itself (D-092's catalog), when an agent of the CLI names no model.
    /// Empty for a row whose agents all name theirs, and for `chef`.
    #[serde(default)]
    pub listed: Vec<ListingWire>,
    /// The column each row runs in now, by row, in row order (read only): its pool's
    /// profile, or the plan's own column for `auto`. A pin elsewhere has no effect yet.
    #[serde(default)]
    pub active: Vec<String>,
    /// Every cell's resolution now (read only; ignored by `settings/set`).
    #[serde(default)]
    pub preview: Vec<PreviewWire>,
}

/// [`ListingWire::problem`] while the CLI is being asked.
pub const LIST_READING: &str = "reading the list…";

/// One row's CLI's own models, apart from the configured agents (#563).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListingWire {
    /// The CLI's current models, as it lists them (`codex debug models`, …).
    #[serde(default)]
    pub models: Vec<String>,
    /// Why the list is missing: the CLI could not list them, or it is not read yet
    /// ([`LIST_READING`]: a later `settings/get` has it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// `settings/set`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSettingsParams {
    /// The new matrix (`targets`, `models`, `listed`, `active` and `preview` are ignored).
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

/// `/settings` (R7.O6): the office's values as `config.toml` holds them now.
pub const METHOD_CONFIG_GET: &str = "config/get";
/// Writes changed `/settings` values into `config.toml`, keeping the rest of the file.
pub const METHOD_CONFIG_SET: &str = "config/set";
/// Re-reads `config.toml` and applies the values that can change while the daemon runs
/// (#148, D-071).
pub const METHOD_CONFIG_RELOAD: &str = "config/reload";

/// One pool's session limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolLimitWire {
    /// The pool's name in `config.toml`.
    pub pool: String,
    /// `max_concurrent`.
    pub max_concurrent: u32,
}

/// One CLI the user can turn on and off (D-131).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSwitchWire {
    /// The CLI: a runtime, or an ACP agent's id.
    pub cli: String,
    /// Whether it gets new work.
    pub on: bool,
}

/// `config/get`'s result and `config/set`'s parameters and answer. `config/set` only
/// writes the file; `config/reload` then applies every value here without a restart.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigWire {
    /// Every pool's limit, in name order.
    #[serde(default)]
    pub pools: Vec<PoolLimitWire>,
    /// `[chef] reserve` in whole percent: the share of Chef's pool kept for Chef
    /// (0 to 49).
    #[serde(default)]
    pub reserve_percent: u32,
    /// `[chef] spare_below` in whole percent.
    #[serde(default)]
    pub spare_below_percent: u32,
    /// `[chef] auto_start`.
    #[serde(default)]
    pub auto_start: bool,
    /// `[chef] merge`: `auto` or `ask`.
    #[serde(default)]
    pub merge: String,
    /// `[chef] overrule_window` in seconds: how long the user may stop what Chef
    /// allows (D-068); `0` is off.
    #[serde(default)]
    pub overrule_window: u32,
    /// `[sandbox] default` (D-067): new tasks run in the sandbox. `/settings` shows it
    /// read-only; only `/sandbox` changes it, after a confirmation.
    #[serde(default)]
    pub sandbox: bool,
    /// Every CLI an agent runs on, in name order (`[clis] off`). `config/set` leaves a
    /// CLI that is not listed as it is.
    #[serde(default)]
    pub clis: Vec<CliSwitchWire>,
}

/// `config/reload`'s answer: the keys that changed, as dotted `config.toml` paths
/// (`pools.claude-max.max_concurrent`, `chef.merge`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReloadWire {
    /// Keys now in force; new limits apply to the next routing decision, running tasks
    /// keep going.
    #[serde(default)]
    pub live: Vec<String>,
    /// Keys that differ from the file but apply only after `openchef daemon stop`.
    #[serde(default)]
    pub restart: Vec<String>,
}

impl Client {
    /// The `/settings` values in `config.toml`.
    ///
    /// # Errors
    ///
    /// When the call fails or the file does not load.
    pub async fn config(&self) -> Result<ConfigWire, Error> {
        self.call(METHOD_CONFIG_GET, &serde_json::json!({})).await
    }

    /// Writes `values` into `config.toml`; answers the file's values after it.
    ///
    /// # Errors
    ///
    /// When the call fails or the configuration refuses a value (nothing is written).
    pub async fn set_config(&self, values: &ConfigWire) -> Result<ConfigWire, Error> {
        self.call(METHOD_CONFIG_SET, values).await
    }

    /// Turns one CLI on or off in `config.toml` (D-131), leaving every other value as it
    /// is there.
    ///
    /// # Errors
    ///
    /// When the call fails or no agent runs on the CLI (nothing is written).
    pub async fn switch_cli(&self, switch: &CliSwitchWire) -> Result<ConfigWire, Error> {
        self.call(METHOD_CONFIG_SET, &serde_json::json!({ "clis": [switch] }))
            .await
    }

    /// Re-reads `config.toml` and applies what can change live.
    ///
    /// # Errors
    ///
    /// When the call fails or the file does not load (nothing changes then).
    pub async fn reload_config(&self) -> Result<ReloadWire, Error> {
        self.call(METHOD_CONFIG_RELOAD, &serde_json::json!({}))
            .await
    }
}
