//! `[models]` (R6.7d, D-045): per effort profile and runtime (or Chef), the model and
//! effort the user pinned over §7.4's automatic choice. Every cell defaults to `auto`,
//! so nothing changes until a user pins.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use openchef_core::Effort;

use crate::model::{EffortProfile, PlanTier, Runtime, Strategy};

openchef_core::string_enum! {
    /// A column of the `/model` matrix: the effort profile a pool runs at now.
    pub enum Column: "model column" {
        /// `economy` (and `minimal`).
        Economy => "economy",
        /// `balanced`.
        Balanced => "balanced",
        /// `quality`.
        Quality => "quality",
    }
}

/// A row of the `/model` matrix: the supervising agent (D-046) or one runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Target {
    /// Chef, the supervising agent.
    Chef,
    /// Agents running on this CLI.
    Runtime(Runtime),
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chef => f.write_str("chef"),
            Self::Runtime(r) => f.write_str(r.as_str()),
        }
    }
}

impl FromStr for Target {
    type Err = openchef_core::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "chef" {
            Ok(Self::Chef)
        } else {
            s.parse().map(Self::Runtime)
        }
    }
}

/// One cell: a pinned model and effort; `None` is `auto`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pin {
    /// Only agents with this model (as configured) may be chosen.
    pub model: Option<String>,
    /// This effort, bypassing profile and quota adaptation (like `--effort`).
    pub effort: Option<Effort>,
}

impl Pin {
    /// Both parts are `auto`.
    #[must_use]
    pub const fn is_auto(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }
}

/// The `[models]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Models {
    /// One effort profile for every pool, instead of each pool's own.
    pub profile: Option<EffortProfile>,
    /// The implement phase's selection strategy, instead of `[routing.implement]`'s.
    pub strategy: Option<Strategy>,
    /// Pinned cells; absent cells are `auto`.
    pub pins: BTreeMap<(Column, Target), Pin>,
}

impl Models {
    /// The pin of a cell, if it pins anything.
    #[must_use]
    pub fn pin(&self, column: Column, target: Target) -> Option<&Pin> {
        self.pins.get(&(column, target)).filter(|p| !p.is_auto())
    }

    /// Nothing differs from the defaults.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profile.is_none() && self.strategy.is_none() && self.pins.values().all(Pin::is_auto)
    }
}

/// The column a pool runs in: its profile, `minimal` with `economy`, and `auto` by the
/// plan's start (entry plans economy, larger plans balanced, §7.4).
#[must_use]
pub const fn column(profile: EffortProfile, plan: Option<PlanTier>) -> Column {
    match profile {
        EffortProfile::Minimal | EffortProfile::Economy => Column::Economy,
        EffortProfile::Balanced => Column::Balanced,
        EffortProfile::Quality => Column::Quality,
        EffortProfile::Auto => match plan {
            Some(PlanTier::Free | PlanTier::Pro | PlanTier::Plus) => Column::Economy,
            Some(
                PlanTier::Max
                | PlanTier::Ultra
                | PlanTier::Team
                | PlanTier::Enterprise
                | PlanTier::Api,
            )
            | None => Column::Balanced,
        },
    }
}
