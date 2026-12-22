//! Quota windows, sources (L1/L2/L3), health and admission (`docs/architecture.md` §10).
//!
//! Observations from the CLIs' own streams (L1), out-of-band probes (L2) and estimates
//! (L3) are normalized to utilization in `[0, 1]` with absolute reset times, merged per
//! window, and turned into a health level and an admission decision the router uses.
//!
//! Everything here is plain state with `&mut self` methods and an explicit `now`: the
//! quota service owns it inside one actor (D-030), so nothing in this crate locks.

mod admission;
mod health;
mod probe;
mod providers;
mod state;

use time::OffsetDateTime;

pub use admission::{Admission, MARGIN, SMALL_STEP, admit, estimate, headroom, spent};
pub use health::{EXHAUSTED_AT, Health, RED_AT, STALE_AFTER, YELLOW_AT, health_of, reset_at};
pub use openchef_runtime::BoxFuture;
pub use probe::{Fetcher, MIN_INTERVAL, Parser, Prober};
pub use providers::{agy_probe, claude_probe, codex_probe, parse_agy, parse_claude, parse_codex};
pub use state::{Observation, Source, State, Tracker, Window, from_signal};

/// Why a probe could not be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// A CLI's answer lacks the fields OpenChef relies on. The probe disables itself
    /// (§10.2: fail closed) until the daemon restarts.
    #[error("quota: {probe} usage answer changed shape ({reason}); probe disabled")]
    ShapeChanged {
        /// The probe ("claude", "codex").
        probe: String,
        /// Which field was missing or malformed.
        reason: String,
    },
    /// The probe is backing off (repeated failures, or its minimum interval).
    #[error("quota: probe is backing off until {until}")]
    Muted {
        /// When the probe may run again.
        until: OffsetDateTime,
    },
    /// The probe was turned off with the kill switch.
    #[error("quota: probe is disabled")]
    Disabled,
    /// The CLI did not start, failed, took too long or showed no limits.
    #[error("quota: {cli} did not tell its usage: {reason}")]
    Request {
        /// The CLI asked.
        cli: String,
        /// What failed.
        reason: String,
    },
    /// The probe was cancelled.
    #[error("quota: asking {cli} for its usage was cancelled")]
    Cancelled {
        /// The CLI asked.
        cli: String,
    },
}
