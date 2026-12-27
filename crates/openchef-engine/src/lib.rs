//! Drives tasks through their steps (`docs/architecture.md` §7), ported from Go
//! `internal/engine`: it opens agent sessions on routed agents, runs turns with timeouts
//! and loop detection, verifies, commits, retries, fails over to another pool when
//! quota runs out, and parks a task in `waiting_quota` or `needs_attention` when it
//! cannot continue.

pub mod arbiter;
mod arbitrating;
pub mod audit;
mod auditing;
pub mod ballot;
pub mod breakers;
mod convening;
pub mod council;
mod councilling;
mod debate;
mod deferred;
mod engine;
mod escalating;
mod events;
pub mod plan;
mod planning;
mod preparing;
mod prompts;
mod recover;
pub mod review;
mod reviewing;
mod router;
mod runtimes;
pub mod service;
mod session;
mod steer;
mod step;
mod team;
mod turn;
pub use turn::MODEL_SWAP;
pub mod verify;

pub use engine::{
    CheckVerify, Clock, Config, ConfineVerify, Engine, Error, Lessons, Limits, PoolExhausted,
    PrepareSandbox, Sleep, SpecFor, left_unchanged,
};
pub use events::{Discard, Event, EventKind, Sink};
pub use router::{Agent, Avoid, Cooldown, NoAgent, Ordered, Router};
pub use runtimes::{DynRuntime, DynSession, Runtimes};
pub use steer::Order;
