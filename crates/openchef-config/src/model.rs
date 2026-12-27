//! The typed configuration and its vocabularies (§7.3, §7.4, §10, §13).

use std::collections::BTreeMap;
use std::path::Path;

use openchef_core::{Effort, Tier};

use crate::Error;
use crate::raw;

/// Concurrent sessions per pool when `max_concurrent` is omitted.
pub const DEFAULT_MAX_CONCURRENT: u32 = 2;

openchef_core::string_enum! {
    /// A company / CLI family (§4).
    pub enum Provider: "provider" {
        /// Claude Code.
        Anthropic => "anthropic",
        /// Codex.
        OpenAi => "openai",
        /// Antigravity.
        Google => "google",
        /// OpenCode's own models (OpenCode Zen), free or paid.
        OpenCode => "opencode",
        /// Cursor.
        Cursor => "cursor",
        /// An agent of the ACP registry (D-095): its own account, quota not measured.
        Acp => "acp",
    }
}

openchef_core::string_enum! {
    /// How a pool is paid for.
    pub enum Billing: "billing" {
        /// A plan the user already pays for (G4).
        Subscription => "subscription",
        /// Pay per use with an API key.
        Api => "api",
        /// A free tier.
        Free => "free",
    }
}

openchef_core::string_enum! {
    /// The plan behind a pool; drives the `auto` effort start (§7.4).
    pub enum PlanTier: "plan tier" {
        /// Free plan.
        Free => "free",
        /// Claude Pro, Google AI Pro.
        Pro => "pro",
        /// ChatGPT Plus.
        Plus => "plus",
        /// Claude Max.
        Max => "max",
        /// Google Ultra.
        Ultra => "ultra",
        /// Team plans.
        Team => "team",
        /// Enterprise plans.
        Enterprise => "enterprise",
        /// API billing.
        Api => "api",
    }
}

impl PlanTier {
    /// Sessions at once `init` suggests for a plan (R7.O5, D-064): entry plans 2, Max and
    /// team plans 4, Ultra, enterprise and API 6.
    #[must_use]
    pub const fn suggested_sessions(self) -> u32 {
        match self {
            Self::Free | Self::Pro | Self::Plus => 2,
            Self::Max | Self::Team => 4,
            Self::Ultra | Self::Enterprise | Self::Api => 6,
        }
    }
}

openchef_core::string_enum! {
    /// How effort adapts to quota (§7.4).
    pub enum EffortProfile: "effort profile" {
        /// Plan-based start, then adaptive.
        Auto => "auto",
        /// Cheapest possible runs (−2).
        Minimal => "minimal",
        /// Entry plans (−1).
        Economy => "economy",
        /// Large plans (0).
        Balanced => "balanced",
        /// Quality over quota (+1).
        Quality => "quality",
    }
}

openchef_core::string_enum! {
    /// An agent CLI OpenChef drives (§6).
    pub enum Runtime: "runtime" {
        /// Claude Code.
        Claude => "claude",
        /// Codex CLI.
        Codex => "codex",
        /// Antigravity.
        Agy => "agy",
        /// OpenCode.
        OpenCode => "opencode",
        /// Cursor's CLI (`cursor-agent`).
        Cursor => "cursor",
        /// Any other agent of the ACP registry (D-095): the agent's `acp` names it and
        /// the command that starts it.
        Acp => "acp",
    }
}

impl Runtime {
    /// The CLIs OpenChef drives through runtimes of its own, which `doctor` and `init`
    /// look for by name; an [`Runtime::Acp`] agent is found through the registry.
    pub const NATIVE: &[Self] = &[
        Self::Claude,
        Self::Codex,
        Self::Agy,
        Self::OpenCode,
        Self::Cursor,
    ];

    /// The executable `doctor` and `init` look for; none for [`Runtime::Acp`], whose
    /// agent names its own.
    #[must_use]
    pub const fn binary(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::OpenCode => "opencode",
            Self::Cursor => "cursor-agent",
            Self::Acp => "",
        }
    }
}

pub use openchef_core::Capability;

/// How OpenChef starts an agent of the ACP registry (D-095).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpCommand {
    /// The registry id (`qwen-code`): the agent's runtime name inside OpenChef.
    pub id: String,
    /// The executable.
    pub command: std::path::PathBuf,
    /// The arguments that start its ACP server.
    pub args: Vec<String>,
    /// It has no mode that asks before edits and commands, so it runs only inside
    /// OpenChef's sandbox and never as Chef (#538, D-102). `init` sets it from the
    /// handshake.
    pub confined_only: bool,
}

openchef_core::string_enum! {
    /// How the router chooses among eligible agents (§7.4).
    pub enum Strategy: "strategy" {
        /// Spend subscriptions evenly before their windows reset.
        Auto => "auto",
        /// Target shares, smooth weighted round-robin.
        Weighted => "weighted",
        /// The first available agent.
        Ordered => "ordered",
    }
}

openchef_core::string_enum! {
    /// A pipeline phase with its own routing (§7.3).
    pub enum Phase: "phase" {
        /// Planning.
        Plan => "plan",
        /// Implementing steps.
        Implement => "implement",
        /// Reviewing.
        Review => "review",
        /// Cheap helper work (handoff summaries).
        Helper => "helper",
    }
}

openchef_core::string_enum! {
    /// How the TUI arranges the running agents (D-045).
    #[derive(Default)]
    pub enum Layout: "tui layout" {
        /// Every running agent in a cell.
        #[default]
        Grid => "grid",
        /// One agent at a time, the others as tabs.
        Tabs => "tabs",
        /// A list of agents beside the focused one.
        List => "list",
    }
}

openchef_core::string_enum! {
    /// Which glyphs the TUI draws states with (D-058).
    #[derive(Default)]
    pub enum GlyphChoice: "tui glyphs" {
        /// Unicode glyphs, except in a Windows console whose font may lack them.
        #[default]
        Auto => "auto",
        /// Unicode glyphs everywhere (R6.7's look).
        Unicode => "unicode",
        /// Only glyphs that Consolas, the Windows console font, has.
        Console => "console",
    }
}

/// Terminal UI preferences (`[tui]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tui {
    /// The layout the TUI opens with.
    pub layout: Layout,
    /// The glyph set the TUI draws with (`[tui] glyphs`).
    pub glyphs: GlyphChoice,
    /// A command whose output is shown under the status line, as Claude Code's
    /// `statusLine` (`[tui.statusline] command`).
    pub statusline: Option<String>,
}

/// The content of `config.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// Quota buckets, by name.
    pub pools: BTreeMap<String, Pool>,
    /// Named (runtime, model, pool) triples.
    pub agents: BTreeMap<String, Agent>,
    /// Agent selection per phase.
    pub routing: BTreeMap<Phase, PhaseRouting>,
    /// Quota tracking switches.
    pub quota: Quota,
    /// Debate depth and budget (§7.5, `[debate]`).
    pub debate: openchef_core::Debate,
    /// Terminal UI preferences (`[tui]`).
    pub tui: Tui,
    /// Model and effort pins per profile and runtime (`[models]`, R6.7d).
    pub models: crate::models::Models,
    /// The user's risk rules for unattended tasks (`[unattended]`, D-044).
    pub unattended: Unattended,
    /// Where the user's projects live (`[workspace]`, D-049).
    pub workspace: Workspace,
    /// The supervising agent (`[chef]`, D-046).
    pub chef: Chef,
    /// Normal or sandbox mode for new tasks (`[sandbox]`, D-067).
    pub sandbox: Sandbox,
    /// How long a finished task's heavy parts are kept (`[retention]`, #252).
    pub retention: Retention,
    /// Whether Chef's memory is on (`[memory]`, #334).
    pub memory: Memory,
    /// The CLIs the user turned off (`[clis] off`, D-131), as [`Agent::runtime_name`]
    /// names them: their agents get no new work and are never Chef.
    pub clis_off: std::collections::BTreeSet<String>,
}

/// `[retention]` (#252): what OpenChef keeps of a finished task, and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// A done, failed or cancelled task loses its worktrees, logs and table rows this
    /// many days after it finished; 0 keeps everything.
    pub days: u32,
}

impl Default for Retention {
    fn default() -> Self {
        Self { days: 30 }
    }
}

/// `[memory]` (#334): whether Chef keeps and uses its memory (project lessons, agent
/// scorecards, the user's habits).
///
/// When this is off, nothing new is written to Chef's memory and nothing is read into
/// prompts; notes already stored stay until the user deletes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// Chef's memory is on; `true` unless set.
    pub enabled: bool,
}

impl Default for Memory {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// `[sandbox]` (D-067): whether new tasks run in OpenChef's OS sandbox.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// Sandbox mode: new tasks run in the sandbox. Off (normal mode) unless set; the TUI
    /// changes it only through `/sandbox`, with a confirmation.
    pub default: bool,
}

/// `[chef]`: the supervising agent (D-046). Durations are seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Chef {
    /// At most one digest this often while any attempt runs; none while idle.
    pub heartbeat: u32,
    /// An attempt with no event for this long is reported to Chef as stalled.
    pub stall_after: u32,
    /// How long Chef has for a request routed to it before the user gets it.
    pub decide_within: u32,
    /// How long the user may stop a request Chef allowed on the host while a TUI
    /// watches its folder; `0` turns the hold off (D-068).
    pub overrule_window: u32,
    /// The share of Chef's pool kept for Chef: workers stop using it there.
    pub reserve: f64,
    /// Below this share left on Chef's pool, workers are weighed away from it in
    /// proportion, until `reserve` closes it (R7.O5, D-065).
    pub spare_below: f64,
    /// Chef starts work once a plan is approved, without the user saying so (R7.O2).
    pub auto_start: bool,
    /// Whether Chef merges finished work by itself or asks first (R7.O2).
    pub merge: MergePolicy,
}

/// `[chef] merge` (R7.O2): who agrees to merging a finished task.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MergePolicy {
    /// Chef merges finished, verified and reviewed work by itself.
    #[default]
    Auto,
    /// Chef merges only with a user message that agrees.
    Ask,
}

impl MergePolicy {
    /// The configuration value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
        }
    }
}

impl Default for Chef {
    fn default() -> Self {
        Self {
            heartbeat: 300,
            stall_after: 180,
            decide_within: 60,
            overrule_window: 2,
            reserve: 0.20,
            spare_below: 0.40,
            auto_start: false,
            merge: MergePolicy::Auto,
        }
    }
}

/// `[workspace]`: folders holding the projects a request can name (D-049, D-053); with
/// the folders tasks ran in, they are where `project/find` looks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// Folders holding projects; `~/` means the user's home.
    pub roots: Vec<String>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            // Where people keep projects; missing ones are skipped. `project/find` looks
            // two levels deep, so `~/Documents` also reaches `~/Documents/GitHub/x`.
            roots: [
                "~/Documents/GitHub",
                "~/GitHub",
                "~/Projects",
                "~/projects",
                "~/Developer",
                "~/dev",
                "~/src",
                "~/code",
                "~/repos",
                "~/workspace",
                "~/Desktop",
                "~/Documents",
            ]
            .map(str::to_owned)
            .to_vec(),
        }
    }
}

/// What the daemon log and `doctor` say while `[unattended] i_take_full_responsibility`
/// is on (D-055).
pub const FULL_RESPONSIBILITY_WARNING: &str = "WARNING: [unattended] \
    i_take_full_responsibility is on: while you are away, OpenChef allows critical \
    requests instead of deferring them. You are responsible for what the agents do; \
    OpenChef's authors are not.";

/// `[unattended]`: rules (permission rule syntax, §9.1) checked before the built-in
/// risk classes. A request matching both lists is critical. Every rule parses, or the
/// configuration does not load.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unattended {
    /// Requests OpenChef may allow while the user is away.
    pub routine: Vec<String>,
    /// Requests that always wait for the user.
    pub critical: Vec<String>,
    /// `i_take_full_responsibility` (D-055): while the user is away, OpenChef allows the
    /// critical requests it would defer. Deny rules, OpenChef's own protections, the
    /// user's ask rules and mode changes still hold. Off unless the user sets it.
    pub full_responsibility: bool,
}

/// One quota bucket the user owns.
#[derive(Debug, Clone, PartialEq)]
pub struct Pool {
    /// Who provides it.
    pub provider: Provider,
    /// How it is paid for.
    pub billing: Billing,
    /// The plan, when known.
    pub plan_tier: Option<PlanTier>,
    /// Sessions that may run on it at once.
    pub max_concurrent: u32,
    /// How effort adapts on this pool.
    pub effort_profile: EffortProfile,
    /// The environment variable holding the key (API pools only).
    pub api_key_env: Option<String>,
    /// Daily USD budget (API pools only, §10.3).
    pub daily_budget_usd: Option<f64>,
    /// Monthly USD budget (API pools only).
    pub monthly_budget_usd: Option<f64>,
    /// An API pool works while the user is away too (D-093); off by default, so a
    /// night away never runs up a bill nobody watched.
    pub use_while_away: bool,
}

/// A named (runtime, model, pool) triple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    /// The CLI that runs it.
    pub runtime: Runtime,
    /// Passed to the runtime as-is; `None` uses the runtime's default model.
    pub model: Option<String>,
    /// The pool it spends.
    pub pool: String,
    /// Capability tier.
    pub tier: Tier,
    /// Pinned effort, if any.
    pub effort: Option<Effort>,
    /// For [`Runtime::Acp`]: which registry agent, and how to start it.
    pub acp: Option<AcpCommand>,
    /// What it takes in beyond text (D-096); `None` uses what is known of its CLI.
    pub capabilities: Option<Vec<Capability>>,
}

impl Agent {
    /// What it takes in beyond text (D-096): the configured list, else what is known of
    /// its CLI. Known defaults are a first guess the model comparison of v0.1.1 tunes.
    #[must_use]
    pub fn capabilities(&self) -> Vec<Capability> {
        use Capability::{Audio, Image, LongContext, Video, Web};
        if let Some(c) = &self.capabilities {
            return c.clone();
        }
        let gemini = || vec![Audio, Image, Video, LongContext];
        match self.runtime {
            Runtime::Agy => gemini(),
            Runtime::Claude | Runtime::Cursor => vec![Image],
            Runtime::Codex => vec![Image, Web],
            Runtime::OpenCode => Vec::new(),
            Runtime::Acp => match self.acp.as_ref().map(|a| a.id.as_str()) {
                Some("gemini") => gemini(),
                Some("qwen-code" | "kimi" | "kimi-code" | "github-copilot-cli") => vec![Image],
                Some(_) | None => Vec::new(),
            },
        }
    }

    /// Takes in what an ACP agent's handshake says its prompts take (D-095): audio and
    /// image follow `promptCapabilities`; what the handshake cannot tell (video, long
    /// context, web) keeps the default. Stays unset while it matches the default.
    pub fn with_prompt_capabilities(&mut self, audio: bool, image: bool) {
        let default = self.capabilities();
        let mut told: Vec<Capability> = default
            .iter()
            .copied()
            .filter(|c| !matches!(c, Capability::Audio | Capability::Image))
            .collect();
        if audio {
            told.push(Capability::Audio);
        }
        if image {
            told.push(Capability::Image);
        }
        let same = told.len() == default.len() && told.iter().all(|c| default.contains(c));
        if !same {
            self.capabilities = Some(told);
        }
    }

    /// The runtime name the engine and the sandbox know it by: the registry id for an
    /// ACP agent, else the runtime's own name.
    #[must_use]
    pub fn runtime_name(&self) -> String {
        self.acp
            .as_ref()
            .map_or_else(|| self.runtime.to_string(), |a| a.id.clone())
    }
}

/// Agent selection for one phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhaseRouting {
    /// How to choose.
    pub strategy: Strategy,
    /// Eligible agents, in preference order.
    pub agents: Vec<String>,
    /// Target shares (`weighted` only).
    pub weights: BTreeMap<String, u32>,
}

/// Quota tracking switches (§10.2).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Quota {
    /// L2 probes for every provider; `None` means on.
    pub probes: Option<bool>,
    /// Per-provider switches.
    pub providers: BTreeMap<Provider, bool>,
}

impl Quota {
    /// Whether L2 probes may run for `provider`. A global `false` wins over everything.
    #[must_use]
    pub fn probes_enabled(&self, provider: Provider) -> bool {
        if self.probes == Some(false) {
            return false;
        }
        self.providers.get(&provider).copied().unwrap_or(true)
    }
}

impl Config {
    /// Reads, checks and returns the configuration at `path`.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NotFound {
                    path: path.to_path_buf(),
                });
            }
            Err(source) => {
                return Err(Error::Read {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        Self::parse(&text).map_err(|e| e.in_file(path.to_path_buf()))
    }

    /// Parses and checks TOML content.
    pub fn parse(text: &str) -> Result<Self, Error> {
        raw::parse(text)
    }

    /// Encodes the configuration as TOML, in a stable key order meant to be read and
    /// edited by people.
    pub fn to_toml(&self) -> Result<String, Error> {
        raw::encode(self)
    }

    /// Writes the configuration to `path` atomically (a temporary file in the same
    /// directory, then a rename), readable only by the user on Unix.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        self.save_with_header(path, "")
    }

    /// [`Config::save`] with a comment block (or any text) written before the TOML.
    pub fn save_with_header(&self, path: &Path, header: &str) -> Result<(), Error> {
        self.save_framed(path, header, "")
    }

    /// [`Config::save`] with text before and after the TOML, e.g. a commented table
    /// for the user to fill in. The caller makes sure the whole still parses.
    pub fn save_framed(&self, path: &Path, header: &str, footer: &str) -> Result<(), Error> {
        let text = format!("{header}{}{footer}", self.to_toml()?);
        crate::paths::write_private_atomic(path, text.as_bytes())
    }
}
