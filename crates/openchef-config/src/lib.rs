//! OpenChef's configuration (`docs/architecture.md` §13): file locations, and loading,
//! validating and generating `config.toml` (pools, agents, routing, quota).
//!
//! Loading is "parse, don't validate": the file is read into loosely typed raw
//! structures, every problem is collected (unknown keys with their line, unknown values,
//! broken references), and only a fully valid file becomes a typed [`Config`].

mod acp_check;
pub mod acp_registry;
pub mod catalog;
mod defaults;
mod doctor;
mod edit;
mod error;
mod model;
pub mod model_cards;
mod models;
mod paths;
mod raw;

pub use acp_check::{AcpAgent, NOT_ACP};
pub use defaults::{default_config, with_acp_agents};
pub use doctor::{CommandOutput, Detector, Login, Runner, RuntimeStatus, SystemRunner};
pub use edit::{with_value, with_values};
pub use error::Error;
pub use model::{
    AcpCommand, Agent, Billing, Capability, Chef, Config, DEFAULT_MAX_CONCURRENT, EffortProfile,
    FULL_RESPONSIBILITY_WARNING, GlyphChoice, Layout, Memory, MergePolicy, Phase, PhaseRouting,
    PlanTier, Pool, Provider, Quota, Retention, Runtime, Sandbox, Strategy, Tui, Unattended,
    Workspace,
};
pub use models::{Column, Models, Pin, Target, column};
pub use paths::{HOME_ENV, Paths, write_private_atomic};
pub use raw::with_models;
