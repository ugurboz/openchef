//! The file format: unknown-key detection with positions, loosely typed decoding, and
//! validation into the typed [`Config`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::str::FromStr;

use openchef_core::{Debate, DebateDepth, Effort, Importance, Tier};
use serde::{Deserialize, Serialize};
use toml::de::{DeTable, DeValue};

use crate::Error;
use crate::model::{
    Agent, Billing, Capability, Config, DEFAULT_MAX_CONCURRENT, EffortProfile, GlyphChoice, Layout,
    Phase, PhaseRouting, PlanTier, Pool, Provider, Quota, Runtime, Strategy, Tui,
};
use crate::models::{Column, Models, Pin, Target};

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawConfig {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pools: BTreeMap<String, RawPool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    agents: BTreeMap<String, RawAgent>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    routing: BTreeMap<String, RawPhase>,
    #[serde(default, skip_serializing_if = "RawQuota::is_empty")]
    quota: RawQuota,
    #[serde(default, skip_serializing_if = "RawDebate::is_empty")]
    debate: RawDebate,
    #[serde(default, skip_serializing_if = "RawTui::is_empty")]
    tui: RawTui,
    #[serde(default, skip_serializing_if = "RawModels::is_empty")]
    models: RawModels,
    #[serde(default, skip_serializing_if = "RawUnattended::is_empty")]
    unattended: RawUnattended,
    #[serde(default, skip_serializing_if = "RawWorkspace::is_empty")]
    workspace: RawWorkspace,
    #[serde(default, skip_serializing_if = "RawChef::is_empty")]
    chef: RawChef,
    #[serde(default, skip_serializing_if = "RawSandbox::is_empty")]
    sandbox: RawSandbox,
    #[serde(default, skip_serializing_if = "RawRetention::is_empty")]
    retention: RawRetention,
    #[serde(default, skip_serializing_if = "RawMemory::is_empty")]
    memory: RawMemory,
    #[serde(default, skip_serializing_if = "RawClis::is_empty")]
    clis: RawClis,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawClis {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    off: Vec<String>,
}

impl From<&BTreeSet<String>> for RawClis {
    fn from(off: &BTreeSet<String>) -> Self {
        Self {
            off: off.iter().cloned().collect(),
        }
    }
}

impl RawClis {
    const fn is_empty(&self) -> bool {
        self.off.is_empty()
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawRetention {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    days: Option<u32>,
}

impl RawRetention {
    const fn is_empty(&self) -> bool {
        self.days.is_none()
    }
}

impl From<crate::model::Retention> for RawRetention {
    /// The default is not written.
    fn from(r: crate::model::Retention) -> Self {
        Self {
            days: (r != crate::model::Retention::default()).then_some(r.days),
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawMemory {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
}

impl RawMemory {
    const fn is_empty(&self) -> bool {
        self.enabled.is_none()
    }
}

impl From<crate::model::Memory> for RawMemory {
    /// The default is not written.
    fn from(m: crate::model::Memory) -> Self {
        Self {
            enabled: (m != crate::model::Memory::default()).then_some(m.enabled),
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawSandbox {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default: Option<bool>,
}

impl From<crate::model::Sandbox> for RawSandbox {
    /// Normal mode (the default) is not written.
    fn from(s: crate::model::Sandbox) -> Self {
        Self {
            default: s.default.then_some(true),
        }
    }
}

impl RawSandbox {
    const fn is_empty(&self) -> bool {
        self.default.is_none()
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawChef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heartbeat: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stall_after: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decide_within: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overrule_window: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reserve: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spare_below: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    auto_start: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    merge: Option<String>,
}

impl RawChef {
    const fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.heartbeat.is_none()
            && self.stall_after.is_none()
            && self.decide_within.is_none()
            && self.overrule_window.is_none()
            && self.reserve.is_none()
            && self.spare_below.is_none()
            && self.auto_start.is_none()
            && self.merge.is_none()
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawWorkspace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roots: Option<Vec<String>>,
}

impl RawWorkspace {
    const fn is_empty(&self) -> bool {
        self.roots.is_none()
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawUnattended {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    routine: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    critical: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    i_take_full_responsibility: bool,
}

impl RawUnattended {
    const fn is_empty(&self) -> bool {
        self.routine.is_empty() && self.critical.is_empty() && !self.i_take_full_responsibility
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawModels {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strategy: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    economy: BTreeMap<String, RawPin>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    balanced: BTreeMap<String, RawPin>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    quality: BTreeMap<String, RawPin>,
}

impl RawModels {
    fn is_empty(&self) -> bool {
        self.profile.is_none()
            && self.strategy.is_none()
            && self.economy.is_empty()
            && self.balanced.is_empty()
            && self.quality.is_empty()
    }

    fn column(&self, c: Column) -> &BTreeMap<String, RawPin> {
        match c {
            Column::Economy => &self.economy,
            Column::Balanced => &self.balanced,
            Column::Quality => &self.quality,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawPin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawTui {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    glyphs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    statusline: Option<RawStatusLine>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawStatusLine {
    #[serde(default)]
    command: String,
}

impl RawTui {
    const fn is_empty(&self) -> bool {
        self.layout.is_none() && self.glyphs.is_none() && self.statusline.is_none()
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawPool {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    billing: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_concurrent: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    daily_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    monthly_budget_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    use_while_away: Option<bool>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawAgent {
    #[serde(default)]
    runtime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default)]
    pool: String,
    #[serde(default)]
    tier: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acp: Option<RawAcp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capabilities: Option<Vec<String>>,
}

/// `[agents.<name>.acp]` (D-095).
#[derive(Debug, Default, Deserialize, Serialize)]
struct RawAcp {
    #[serde(default)]
    id: String,
    #[serde(default)]
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    confined_only: bool,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawPhase {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strategy: Option<String>,
    #[serde(default)]
    agents: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    weights: BTreeMap<String, i64>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawQuota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    probes: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    providers: BTreeMap<String, bool>,
}

impl RawQuota {
    fn is_empty(&self) -> bool {
        self.probes.is_none() && self.providers.is_empty()
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawDebate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_turns_per_task: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    low: Option<RawDepth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    normal: Option<RawDepth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    high: Option<RawDepth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    critical: Option<RawDepth>,
}

impl RawDebate {
    fn is_empty(&self) -> bool {
        self.max_turns_per_task.is_none()
            && self.low.is_none()
            && self.normal.is_none()
            && self.high.is_none()
            && self.critical.is_none()
    }

    const fn level(&self, importance: Importance) -> Option<&RawDepth> {
        match importance {
            Importance::Low => self.low.as_ref(),
            Importance::Normal => self.normal.as_ref(),
            Importance::High => self.high.as_ref(),
            Importance::Critical => self.critical.as_ref(),
        }
    }

    const fn level_mut(&mut self, importance: Importance) -> &mut Option<RawDepth> {
        match importance {
            Importance::Low => &mut self.low,
            Importance::Normal => &mut self.normal,
            Importance::High => &mut self.high,
            Importance::Critical => &mut self.critical,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct RawDepth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    council_critics: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    council_rounds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_rounds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audit: Option<bool>,
}

/// Which keys a table may hold. `Free` tables take any key (names chosen by the user).
#[derive(Clone, Copy)]
enum Schema {
    Keys(&'static [(&'static str, Schema)]),
    /// A map from user-chosen names to tables of this schema.
    Named(&'static Schema),
    Free,
    Leaf,
}

const POOL: Schema = Schema::Keys(&[
    ("provider", Schema::Leaf),
    ("billing", Schema::Leaf),
    ("plan_tier", Schema::Leaf),
    ("max_concurrent", Schema::Leaf),
    ("effort_profile", Schema::Leaf),
    ("api_key_env", Schema::Leaf),
    ("daily_budget_usd", Schema::Leaf),
    ("monthly_budget_usd", Schema::Leaf),
    ("use_while_away", Schema::Leaf),
]);
const AGENT: Schema = Schema::Keys(&[
    ("runtime", Schema::Leaf),
    ("model", Schema::Leaf),
    ("pool", Schema::Leaf),
    ("tier", Schema::Leaf),
    ("effort", Schema::Leaf),
    ("capabilities", Schema::Leaf),
    (
        "acp",
        Schema::Keys(&[
            ("id", Schema::Leaf),
            ("command", Schema::Leaf),
            ("args", Schema::Leaf),
            ("confined_only", Schema::Leaf),
        ]),
    ),
]);
const PHASE: Schema = Schema::Keys(&[
    ("strategy", Schema::Leaf),
    ("agents", Schema::Leaf),
    ("weights", Schema::Free),
]);
const QUOTA: Schema = Schema::Keys(&[("probes", Schema::Leaf), ("providers", Schema::Free)]);
const DEPTH: Schema = Schema::Keys(&[
    ("council_critics", Schema::Leaf),
    ("council_rounds", Schema::Leaf),
    ("review_rounds", Schema::Leaf),
    ("audit", Schema::Leaf),
]);
const DEBATE: Schema = Schema::Keys(&[
    ("max_turns_per_task", Schema::Leaf),
    ("low", DEPTH),
    ("normal", DEPTH),
    ("high", DEPTH),
    ("critical", DEPTH),
]);
const STATUS_LINE: Schema = Schema::Keys(&[("command", Schema::Leaf)]);
const PIN: Schema = Schema::Keys(&[("model", Schema::Leaf), ("effort", Schema::Leaf)]);
const MODELS: Schema = Schema::Keys(&[
    ("profile", Schema::Leaf),
    ("strategy", Schema::Leaf),
    ("economy", Schema::Named(&PIN)),
    ("balanced", Schema::Named(&PIN)),
    ("quality", Schema::Named(&PIN)),
]);
const TUI: Schema = Schema::Keys(&[
    ("layout", Schema::Leaf),
    ("glyphs", Schema::Leaf),
    ("statusline", STATUS_LINE),
]);
const UNATTENDED: Schema = Schema::Keys(&[
    ("routine", Schema::Leaf),
    ("critical", Schema::Leaf),
    ("i_take_full_responsibility", Schema::Leaf),
]);
const ROOT: Schema = Schema::Keys(&[
    ("pools", Schema::Named(&POOL)),
    ("agents", Schema::Named(&AGENT)),
    ("routing", Schema::Named(&PHASE)),
    ("quota", QUOTA),
    ("debate", DEBATE),
    ("tui", TUI),
    ("models", MODELS),
    ("unattended", UNATTENDED),
    ("workspace", Schema::Keys(&[("roots", Schema::Leaf)])),
    ("sandbox", Schema::Keys(&[("default", Schema::Leaf)])),
    ("retention", Schema::Keys(&[("days", Schema::Leaf)])),
    ("memory", Schema::Keys(&[("enabled", Schema::Leaf)])),
    ("clis", Schema::Keys(&[("off", Schema::Leaf)])),
    (
        "chef",
        Schema::Keys(&[
            ("enabled", Schema::Leaf),
            ("heartbeat", Schema::Leaf),
            ("stall_after", Schema::Leaf),
            ("decide_within", Schema::Leaf),
            ("overrule_window", Schema::Leaf),
            ("reserve", Schema::Leaf),
            ("spare_below", Schema::Leaf),
            ("auto_start", Schema::Leaf),
            ("merge", Schema::Leaf),
        ]),
    ),
]);

pub(crate) fn parse(text: &str) -> Result<Config, Error> {
    let table = DeTable::parse(text).map_err(|e| syntax(text, &e))?;
    let mut unknown = Vec::new();
    check_keys(text, table.get_ref(), ROOT, "", &mut unknown);
    if !unknown.is_empty() {
        return Err(Error::Invalid {
            path: None,
            problems: unknown,
        });
    }
    let raw: RawConfig = toml::from_str(text).map_err(|e| syntax(text, &e))?;
    validate(&raw).map_err(|problems| Error::Invalid {
        path: None,
        problems,
    })
}

fn syntax(text: &str, e: &toml::de::Error) -> Error {
    let (line, column) = line_col(text, e.span().map_or(0, |s| s.start));
    Error::Syntax {
        path: None,
        line,
        column,
        message: e.message().trim().to_owned(),
    }
}

/// 1-based line and column of byte `offset`.
fn line_col(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rfind('\n').map_or(before.chars().count(), |nl| {
        before[nl + 1..].chars().count()
    }) + 1;
    (line, column)
}

/// Records every key the schema does not know, with its position.
fn check_keys(
    text: &str,
    table: &DeTable<'_>,
    schema: Schema,
    prefix: &str,
    out: &mut Vec<String>,
) {
    for (key, value) in table {
        let name = key.get_ref().as_ref();
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}.{name}")
        };
        let child = match schema {
            Schema::Keys(keys) => {
                let Some((_, child)) = keys.iter().find(|(k, _)| *k == name) else {
                    let (line, column) = line_col(text, key.span().start);
                    out.push(format!(
                        "line {line}, column {column}: unknown key {path:?}"
                    ));
                    continue;
                };
                *child
            }
            Schema::Named(inner) => *inner,
            Schema::Free | Schema::Leaf => continue,
        };
        if let DeValue::Table(inner) = value.get_ref() {
            check_keys(text, inner, child, &path, out);
        }
    }
}

/// Collects problems with their TOML key.
struct Problems(Vec<String>);

impl Problems {
    fn add(&mut self, problem: impl Into<String>) {
        self.0.push(problem.into());
    }

    /// Parses a vocabulary value, recording `key: "value" is not one of …` on failure.
    fn one_of<T: FromStr + Display + Copy + 'static>(
        &mut self,
        key: &str,
        value: &str,
        all: &[T],
    ) -> Option<T> {
        if let Ok(v) = value.parse() {
            return Some(v);
        }
        let allowed: Vec<String> = all.iter().map(ToString::to_string).collect();
        self.add(format!(
            "{key}: {value:?} is not one of {}",
            allowed.join(", ")
        ));
        None
    }
}

fn validate(raw: &RawConfig) -> Result<Config, Vec<String>> {
    let mut p = Problems(Vec::new());
    let pools = validate_pools(&raw.pools, &mut p);
    let agents = validate_agents(&raw.agents, &raw.pools, &mut p);
    let routing = validate_routing(&raw.routing, &raw.agents, &mut p);
    let quota = validate_quota(&raw.quota, &mut p);
    let debate = validate_debate(&raw.debate, &mut p);
    let tui = validate_tui(&raw.tui, &mut p);
    let models = validate_models(&raw.models, &raw.agents, &mut p);
    let unattended = validate_unattended(&raw.unattended, &mut p);
    let workspace = raw
        .workspace
        .roots
        .clone()
        .map_or_else(crate::model::Workspace::default, |roots| {
            crate::model::Workspace { roots }
        });
    let chef = validate_chef(&raw.chef, &mut p);
    let sandbox = crate::model::Sandbox {
        default: raw.sandbox.default.unwrap_or(false),
    };
    let retention = raw
        .retention
        .days
        .map_or_else(crate::model::Retention::default, |days| {
            crate::model::Retention { days }
        });
    let memory = raw
        .memory
        .enabled
        .map_or_else(crate::model::Memory::default, |enabled| {
            crate::model::Memory { enabled }
        });
    let clis_off = validate_clis(&raw.clis, &agents, &mut p);
    if p.0.is_empty() {
        Ok(Config {
            pools,
            agents,
            routing,
            quota,
            debate,
            tui,
            models,
            unattended,
            workspace,
            chef,
            sandbox,
            retention,
            memory,
            clis_off,
        })
    } else {
        Err(p.0)
    }
}

/// `[clis] off` names CLIs an agent runs on: a typo would leave the CLI on unnoticed.
fn validate_clis(
    raw: &RawClis,
    agents: &BTreeMap<String, Agent>,
    p: &mut Problems,
) -> BTreeSet<String> {
    let known: BTreeSet<String> = agents.values().map(Agent::runtime_name).collect();
    for name in raw.off.iter().filter(|n| !known.contains(*n)) {
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        p.add(format!(
            "clis.off: no agent runs on {name:?} (one of: {})",
            known.join(", ")
        ));
    }
    raw.off.iter().cloned().collect()
}

/// `[unattended]` rules must parse as permission rules (§9.1), so a typo shows when
/// the configuration loads, not when a task runs unattended.
fn validate_unattended(raw: &RawUnattended, p: &mut Problems) -> crate::model::Unattended {
    for (key, rules) in [("routine", &raw.routine), ("critical", &raw.critical)] {
        for (i, rule) in rules.iter().enumerate() {
            if let Err(e) = openchef_permissions::Rule::parse(rule) {
                p.add(format!("unattended.{key}[{i}]: {e}"));
            }
        }
    }
    if raw.i_take_full_responsibility && !raw.critical.is_empty() {
        p.add(
            "unattended: critical rules have no effect with i_take_full_responsibility; \
             remove one of them"
                .to_owned(),
        );
    }
    crate::model::Unattended {
        routine: raw.routine.clone(),
        critical: raw.critical.clone(),
        full_responsibility: raw.i_take_full_responsibility,
    }
}

fn validate_pools(raw: &BTreeMap<String, RawPool>, p: &mut Problems) -> BTreeMap<String, Pool> {
    if raw.is_empty() {
        p.add("pools: at least one pool is required");
    }
    let mut out = BTreeMap::new();
    for (name, rp) in raw {
        let key = format!("pools.{name}");
        let provider = p.one_of(&format!("{key}.provider"), &rp.provider, Provider::ALL);
        let billing = p.one_of(&format!("{key}.billing"), &rp.billing, Billing::ALL);
        let plan_tier = match &rp.plan_tier {
            Some(t) => p
                .one_of(&format!("{key}.plan_tier"), t, PlanTier::ALL)
                .map(Some),
            None => Some(None),
        };
        let effort_profile = match &rp.effort_profile {
            Some(e) => p.one_of(&format!("{key}.effort_profile"), e, EffortProfile::ALL),
            None => Some(EffortProfile::Auto),
        };
        let max_concurrent = match rp.max_concurrent {
            None => Some(DEFAULT_MAX_CONCURRENT),
            Some(n) => u32::try_from(n).ok().filter(|n| *n >= 1).or_else(|| {
                p.add(format!("{key}.max_concurrent: must be at least 1"));
                None
            }),
        };
        let is_api = billing == Some(Billing::Api);
        let api_key_env = rp.api_key_env.clone().filter(|s| !s.is_empty());
        // OpenCode keeps its providers' keys itself (D-090).
        let own_keys = provider == Some(Provider::OpenCode);
        match (is_api && !own_keys, &api_key_env) {
            (true, None) => p.add(format!(
                "{key}.api_key_env: required for api billing (subscription keys are never used implicitly)"
            )),
            (false, Some(_)) => p.add(format!("{key}.api_key_env: only allowed with billing = \"api\"")),
            _ => {}
        }
        let daily = rp.daily_budget_usd.unwrap_or(0.0);
        let monthly = rp.monthly_budget_usd.unwrap_or(0.0);
        if daily < 0.0 || monthly < 0.0 {
            p.add(format!("{key}: budgets cannot be negative"));
        }
        if !is_api && (daily > 0.0 || monthly > 0.0) {
            p.add(format!("{key}: USD budgets apply to billing = \"api\" pools; subscriptions have quota windows"));
        }
        // D-093: a pay-per-use pool always has a ceiling.
        if is_api && daily <= 0.0 && monthly <= 0.0 {
            p.add(format!(
                "{key}: an api pool needs daily_budget_usd or monthly_budget_usd (D-093)"
            ));
        }
        let use_while_away = rp.use_while_away.unwrap_or(false);
        if use_while_away && !is_api {
            p.add(format!(
                "{key}.use_while_away: only for billing = \"api\" pools"
            ));
        }
        if let (
            Some(provider),
            Some(billing),
            Some(plan_tier),
            Some(effort_profile),
            Some(max_concurrent),
        ) = (provider, billing, plan_tier, effort_profile, max_concurrent)
        {
            let pool = Pool {
                provider,
                billing,
                plan_tier,
                max_concurrent,
                effort_profile,
                api_key_env,
                daily_budget_usd: Some(daily).filter(|d| *d > 0.0),
                monthly_budget_usd: Some(monthly).filter(|m| *m > 0.0),
                use_while_away,
            };
            let _previous = out.insert(name.clone(), pool);
        }
    }
    out
}

fn validate_agents(
    raw: &BTreeMap<String, RawAgent>,
    pools: &BTreeMap<String, RawPool>,
    p: &mut Problems,
) -> BTreeMap<String, Agent> {
    if raw.is_empty() {
        p.add("agents: at least one agent is required");
    }
    let mut out = BTreeMap::new();
    for (name, ra) in raw {
        let key = format!("agents.{name}");
        let runtime = p.one_of(&format!("{key}.runtime"), &ra.runtime, Runtime::ALL);
        let tier = p.one_of(&format!("{key}.tier"), &ra.tier, Tier::ALL);
        let effort = match &ra.effort {
            Some(e) => p.one_of(&format!("{key}.effort"), e, Effort::ALL).map(Some),
            None => Some(None),
        };
        if !pools.contains_key(&ra.pool) {
            p.add(format!("{key}.pool: unknown pool {:?}", ra.pool));
        }
        let acp = validate_acp(&key, runtime, ra.acp.as_ref(), p).ok();
        let capabilities = match &ra.capabilities {
            None => Some(None),
            Some(list) => list
                .iter()
                .map(|c| p.one_of(&format!("{key}.capabilities"), c, Capability::ALL))
                .collect::<Option<Vec<_>>>()
                .map(Some),
        };
        if let (Some(runtime), Some(tier), Some(effort), Some(acp), Some(capabilities)) =
            (runtime, tier, effort, acp, capabilities)
        {
            let agent = Agent {
                runtime,
                model: ra.model.clone().filter(|m| !m.is_empty()),
                pool: ra.pool.clone(),
                tier,
                effort,
                acp,
                capabilities,
            };
            let _previous = out.insert(name.clone(), agent);
        }
    }
    out
}

/// An ACP agent's `acp` table (D-095): required for `runtime = "acp"`, refused for any
/// other runtime; its id must not be a native runtime's name. `Err` is a problem,
/// already added.
fn validate_acp(
    key: &str,
    runtime: Option<Runtime>,
    raw: Option<&RawAcp>,
    p: &mut Problems,
) -> Result<Option<crate::model::AcpCommand>, ()> {
    match (runtime, raw) {
        (Some(Runtime::Acp), None) => {
            p.add(format!("{key}.acp: an acp agent needs id and command"));
            Err(())
        }
        (Some(Runtime::Acp), Some(a)) => {
            let id = a.id.trim();
            let native = Runtime::NATIVE.iter().any(|r| r.as_str() == id) || id == "acp";
            if id.is_empty() || a.command.trim().is_empty() {
                p.add(format!("{key}.acp: id and command are required"));
                return Err(());
            }
            if native || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                p.add(format!("{key}.acp.id: {id:?} cannot name an acp agent"));
                return Err(());
            }
            Ok(Some(crate::model::AcpCommand {
                id: id.to_owned(),
                command: a.command.trim().into(),
                args: a.args.clone(),
                confined_only: a.confined_only,
            }))
        }
        (Some(_), Some(_)) => {
            p.add(format!(
                "{key}.acp: only an agent with runtime = \"acp\" has one"
            ));
            Err(())
        }
        (Some(_) | None, None) | (None, Some(_)) => Ok(None),
    }
}

fn validate_routing(
    raw: &BTreeMap<String, RawPhase>,
    agents: &BTreeMap<String, RawAgent>,
    p: &mut Problems,
) -> BTreeMap<Phase, PhaseRouting> {
    let mut out = BTreeMap::new();
    for (name, rp) in raw {
        let key = format!("routing.{name}");
        let phase = p.one_of(&key, name, Phase::ALL);
        let strategy = match &rp.strategy {
            Some(s) => p.one_of(&format!("{key}.strategy"), s, Strategy::ALL),
            None => Some(Strategy::Auto),
        };
        if rp.agents.is_empty() {
            p.add(format!("{key}.agents: at least one agent is required"));
        }
        let mut seen = Vec::new();
        for agent in &rp.agents {
            if !agents.contains_key(agent) {
                p.add(format!("{key}.agents: unknown agent {agent:?}"));
            }
            if seen.contains(&agent) {
                p.add(format!("{key}.agents: {agent:?} listed twice"));
            }
            seen.push(agent);
        }
        let weights = validate_weights(&key, rp, strategy, p);
        if let (Some(phase), Some(strategy)) = (phase, strategy) {
            let routing = PhaseRouting {
                strategy,
                agents: rp.agents.clone(),
                weights,
            };
            let _previous = out.insert(phase, routing);
        }
    }
    out
}

fn validate_weights(
    key: &str,
    rp: &RawPhase,
    strategy: Option<Strategy>,
    p: &mut Problems,
) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    if strategy != Some(Strategy::Weighted) {
        if !rp.weights.is_empty() {
            p.add(format!(
                "{key}.weights: only used with strategy = \"weighted\""
            ));
        }
        return out;
    }
    if rp.weights.is_empty() {
        p.add(format!(
            "{key}.weights: required with strategy = \"weighted\""
        ));
        return out;
    }
    for (agent, weight) in &rp.weights {
        if !rp.agents.contains(agent) {
            p.add(format!("{key}.weights: {agent:?} is not in {key}.agents"));
        }
        match u32::try_from(*weight).ok().filter(|w| *w > 0) {
            Some(w) => {
                let _previous = out.insert(agent.clone(), w);
            }
            None => p.add(format!("{key}.weights.{agent}: must be a positive integer")),
        }
    }
    out
}

/// `auto` or the value, parsed.
fn auto_or<T: FromStr + Display + Copy + 'static>(
    p: &mut Problems,
    key: &str,
    value: Option<&str>,
    all: &[T],
) -> Option<T> {
    match value {
        None | Some("auto") => None,
        Some(v) => p.one_of(key, v, all),
    }
}

fn validate_models(
    raw: &RawModels,
    agents: &BTreeMap<String, RawAgent>,
    p: &mut Problems,
) -> Models {
    let mut models = Models {
        profile: auto_or(
            p,
            "models.profile",
            raw.profile.as_deref(),
            EffortProfile::ALL,
        ),
        strategy: raw
            .strategy
            .as_deref()
            .and_then(|v| p.one_of("models.strategy", v, Strategy::ALL)),
        pins: BTreeMap::new(),
    };
    for column in Column::ALL {
        for (name, pin) in raw.column(*column) {
            let key = format!("models.{column}.{name}");
            let Ok(target) = name.parse::<Target>() else {
                p.add(format!(
                    "{key}: not chef or a runtime ({})",
                    runtime_names()
                ));
                continue;
            };
            let model = match pin.model.as_deref() {
                None | Some("auto") => None,
                Some(m) if m.trim().is_empty() => {
                    p.add(format!("{key}.model: must not be empty"));
                    None
                }
                Some(m) => {
                    // #563: an agent with no model runs any model its CLI pins; the
                    // daemon checks the CLI lists it. Not for ACP agents, whose models
                    // are each agent's own, nor for Chef's row.
                    let configured = agents.values().any(|a| {
                        let named = a.model.as_deref() == Some(m);
                        match target {
                            Target::Chef => named,
                            Target::Runtime(Runtime::Acp) => {
                                named && a.runtime == Runtime::Acp.as_str()
                            }
                            Target::Runtime(r) => {
                                a.runtime == r.as_str() && (named || a.model.is_none())
                            }
                        }
                    });
                    if !configured {
                        p.add(format!("{key}.model: no agent of {target} has model {m:?}"));
                    }
                    Some(m.to_owned())
                }
            };
            let effort = auto_or(
                p,
                &format!("{key}.effort"),
                pin.effort.as_deref(),
                Effort::ALL,
            );
            models.pins.insert((*column, target), Pin { model, effort });
        }
    }
    models
}

fn runtime_names() -> String {
    Runtime::ALL
        .iter()
        .map(|r| r.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn encode_models(m: &Models) -> RawModels {
    let mut raw = RawModels {
        profile: m.profile.map(|p| p.to_string()),
        strategy: m.strategy.map(|s| s.to_string()),
        ..RawModels::default()
    };
    for ((column, target), pin) in &m.pins {
        if pin.is_auto() {
            continue;
        }
        let cell = RawPin {
            model: pin.model.clone(),
            effort: pin.effort.map(|e| e.to_string()),
        };
        let map = match column {
            Column::Economy => &mut raw.economy,
            Column::Balanced => &mut raw.balanced,
            Column::Quality => &mut raw.quality,
        };
        map.insert(target.to_string(), cell);
    }
    raw
}

/// `text` (a whole `config.toml`) with its `[models]` tables replaced by `models`;
/// every other line, comments included, is kept as it was.
///
/// # Errors
///
/// When `models` cannot be encoded.
pub fn with_models(text: &str, models: &Models) -> Result<String, Error> {
    let mut kept = String::new();
    let mut in_models = false;
    for line in text.lines() {
        let header = line.trim_start();
        if header.starts_with('[') {
            let name = header.trim_start_matches('[').trim_start();
            in_models = name.starts_with("models]")
                || name.starts_with("models.")
                || name.starts_with("models ]");
        }
        if !in_models {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    if models.is_empty() {
        return Ok(kept);
    }
    let section = RawConfig {
        models: encode_models(models),
        ..RawConfig::default()
    };
    let encoded = toml::to_string(&section).map_err(|e| Error::Encode(e.to_string()))?;
    if !kept.is_empty() && !kept.ends_with("\n\n") {
        kept.push('\n');
    }
    kept.push_str(&encoded);
    Ok(kept)
}

fn validate_tui(raw: &RawTui, p: &mut Problems) -> Tui {
    let mut tui = Tui::default();
    if let Some(layout) = raw
        .layout
        .as_deref()
        .and_then(|v| p.one_of("tui.layout", v, Layout::ALL))
    {
        tui.layout = layout;
    }
    if let Some(glyphs) = raw
        .glyphs
        .as_deref()
        .and_then(|v| p.one_of("tui.glyphs", v, GlyphChoice::ALL))
    {
        tui.glyphs = glyphs;
    }
    if let Some(s) = &raw.statusline {
        if s.command.trim().is_empty() {
            p.add("tui.statusline.command: must not be empty");
        } else {
            tui.statusline = Some(s.command.clone());
        }
    }
    tui
}

fn validate_quota(raw: &RawQuota, p: &mut Problems) -> Quota {
    let mut providers = BTreeMap::new();
    for (name, on) in &raw.providers {
        if let Ok(provider) = name.parse::<Provider>() {
            let _previous = providers.insert(provider, *on);
        } else {
            let allowed: Vec<&str> = Provider::ALL.iter().map(|v| v.as_str()).collect();
            p.add(format!(
                "quota.providers.{name}: unknown provider (want one of {})",
                allowed.join(", ")
            ));
        }
    }
    Quota {
        probes: raw.probes,
        providers,
    }
}

/// Turns a debate setting into a count, or records why it is not one.
fn count(key: &str, value: Option<i64>, p: &mut Problems) -> Option<u32> {
    let v = value?;
    let n = u32::try_from(v).ok();
    if n.is_none() {
        p.add(format!("{key}: must be a non-negative integer"));
    }
    n
}

fn validate_chef(raw: &RawChef, p: &mut Problems) -> crate::model::Chef {
    let mut chef = crate::model::Chef::default();
    if raw.enabled.is_some() {
        // Kept readable so an old file gets this message, not "unknown key" (D-062).
        p.add("chef.enabled: Chef cannot be switched off any more (D-062); delete this line");
    }
    for (key, value, field) in [
        ("chef.heartbeat", raw.heartbeat, &mut chef.heartbeat),
        ("chef.stall_after", raw.stall_after, &mut chef.stall_after),
        (
            "chef.decide_within",
            raw.decide_within,
            &mut chef.decide_within,
        ),
    ] {
        match count(key, value, p) {
            Some(0) => p.add(format!("{key}: must be positive (seconds)")),
            Some(n) => *field = n,
            None => {}
        }
    }
    if let Some(n) = count("chef.overrule_window", raw.overrule_window, p) {
        chef.overrule_window = n;
    }
    let timeout = openchef_core::APPROVAL_TIMEOUT.as_secs();
    if u64::from(chef.decide_within) >= timeout {
        // Past the approval timeout a request Chef leaves would expire, never reaching
        // the user.
        p.add(format!(
            "chef.decide_within: must be shorter than the approval timeout ({timeout} s)"
        ));
    }
    if let Some(r) = raw.reserve {
        if (0.0..0.5).contains(&r) {
            chef.reserve = r;
        } else {
            p.add("chef.reserve: must be a share from 0 to below 0.5");
        }
    }
    if let Some(s) = raw.spare_below {
        if (0.0..=1.0).contains(&s) {
            chef.spare_below = s;
        } else {
            p.add("chef.spare_below: must be a share from 0 to 1");
        }
    }
    if chef.spare_below < chef.reserve {
        p.add("chef.spare_below: must not be below chef.reserve");
    }
    if let Some(on) = raw.auto_start {
        chef.auto_start = on;
    }
    match raw.merge.as_deref() {
        None => {}
        Some("auto") => chef.merge = crate::model::MergePolicy::Auto,
        Some("ask") => chef.merge = crate::model::MergePolicy::Ask,
        Some(other) => p.add(format!("chef.merge: must be auto or ask, not {other:?}")),
    }
    chef
}

fn validate_debate(raw: &RawDebate, p: &mut Problems) -> Debate {
    let mut debate = Debate::default();
    if let Some(max) = count("debate.max_turns_per_task", raw.max_turns_per_task, p) {
        if max == 0 {
            p.add("debate.max_turns_per_task: must be positive");
        }
        debate.max_turns_per_task = Some(max);
    }
    for &importance in Importance::ALL {
        let Some(r) = raw.level(importance) else {
            continue;
        };
        let key = format!("debate.{importance}");
        let mut d = debate.depth(importance);
        if let Some(n) = count(&format!("{key}.council_critics"), r.council_critics, p) {
            d.council_critics = n;
        }
        if let Some(n) = count(&format!("{key}.council_rounds"), r.council_rounds, p) {
            d.council_rounds = n;
        }
        if let Some(n) = count(&format!("{key}.review_rounds"), r.review_rounds, p) {
            d.review_rounds = n;
        }
        if let Some(audit) = r.audit {
            d.audit = audit;
        }
        for problem in d.problems() {
            p.add(format!("{key}: {problem}"));
        }
        debate.set_depth(importance, d);
    }
    debate
}

/// The `[debate]` table for `debate`: only what differs from the defaults.
fn encode_debate(debate: &Debate) -> RawDebate {
    let mut raw = RawDebate {
        max_turns_per_task: debate.max_turns_per_task.map(i64::from),
        ..RawDebate::default()
    };
    for &importance in Importance::ALL {
        let (d, table) = (debate.depth(importance), DebateDepth::table(importance));
        if d != table {
            *raw.level_mut(importance) = Some(RawDepth {
                council_critics: Some(i64::from(d.council_critics)),
                council_rounds: Some(i64::from(d.council_rounds)),
                review_rounds: Some(i64::from(d.review_rounds)),
                audit: Some(d.audit),
            });
        }
    }
    raw
}

fn raw_pool(pool: &Pool) -> RawPool {
    RawPool {
        provider: pool.provider.to_string(),
        billing: pool.billing.to_string(),
        plan_tier: pool.plan_tier.map(|t| t.to_string()),
        max_concurrent: Some(i64::from(pool.max_concurrent)),
        effort_profile: Some(pool.effort_profile.to_string()),
        api_key_env: pool.api_key_env.clone(),
        daily_budget_usd: pool.daily_budget_usd,
        monthly_budget_usd: pool.monthly_budget_usd,
        use_while_away: Some(pool.use_while_away).filter(|b| *b),
    }
}

pub(crate) fn encode(config: &Config) -> Result<String, Error> {
    let raw = RawConfig {
        pools: config
            .pools
            .iter()
            .map(|(name, pool)| (name.clone(), raw_pool(pool)))
            .collect(),
        agents: config
            .agents
            .iter()
            .map(|(name, agent)| {
                let raw = RawAgent {
                    runtime: agent.runtime.to_string(),
                    model: agent.model.clone(),
                    pool: agent.pool.clone(),
                    tier: agent.tier.to_string(),
                    effort: agent.effort.map(|e| e.to_string()),
                    capabilities: agent
                        .capabilities
                        .as_ref()
                        .map(|c| c.iter().map(ToString::to_string).collect()),
                    acp: agent.acp.as_ref().map(|a| RawAcp {
                        id: a.id.clone(),
                        command: a.command.to_string_lossy().into_owned(),
                        args: a.args.clone(),
                        confined_only: a.confined_only,
                    }),
                };
                (name.clone(), raw)
            })
            .collect(),
        routing: config
            .routing
            .iter()
            .map(|(phase, routing)| {
                let raw = RawPhase {
                    strategy: Some(routing.strategy.to_string()),
                    agents: routing.agents.clone(),
                    weights: routing
                        .weights
                        .iter()
                        .map(|(a, w)| (a.clone(), i64::from(*w)))
                        .collect(),
                };
                (phase.to_string(), raw)
            })
            .collect(),
        quota: RawQuota {
            probes: config.quota.probes,
            providers: config
                .quota
                .providers
                .iter()
                .map(|(p, on)| (p.to_string(), *on))
                .collect(),
        },
        debate: encode_debate(&config.debate),
        models: encode_models(&config.models),
        unattended: RawUnattended {
            routine: config.unattended.routine.clone(),
            critical: config.unattended.critical.clone(),
            i_take_full_responsibility: config.unattended.full_responsibility,
        },
        chef: {
            let (c, d) = (&config.chef, crate::model::Chef::default());
            RawChef {
                enabled: None,
                heartbeat: (c.heartbeat != d.heartbeat).then_some(i64::from(c.heartbeat)),
                stall_after: (c.stall_after != d.stall_after).then_some(i64::from(c.stall_after)),
                decide_within: (c.decide_within != d.decide_within)
                    .then_some(i64::from(c.decide_within)),
                overrule_window: (c.overrule_window != d.overrule_window)
                    .then_some(i64::from(c.overrule_window)),
                reserve: ((c.reserve - d.reserve).abs() > f64::EPSILON).then_some(c.reserve),
                spare_below: ((c.spare_below - d.spare_below).abs() > f64::EPSILON)
                    .then_some(c.spare_below),
                auto_start: (c.auto_start != d.auto_start).then_some(c.auto_start),
                merge: (c.merge != d.merge).then(|| c.merge.as_str().to_owned()),
            }
        },
        workspace: RawWorkspace {
            roots: (config.workspace != crate::model::Workspace::default())
                .then(|| config.workspace.roots.clone()),
        },
        sandbox: RawSandbox::from(config.sandbox),
        retention: RawRetention::from(config.retention),
        memory: RawMemory::from(config.memory),
        clis: RawClis::from(&config.clis_off),
        tui: RawTui {
            layout: (config.tui.layout != Layout::default()).then(|| config.tui.layout.to_string()),
            glyphs: (config.tui.glyphs != GlyphChoice::default())
                .then(|| config.tui.glyphs.to_string()),
            statusline: config
                .tui
                .statusline
                .as_ref()
                .map(|c| RawStatusLine { command: c.clone() }),
        },
    };
    toml::to_string(&raw).map_err(|e| Error::Encode(e.to_string()))
}
