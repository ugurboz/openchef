//! L2 probes under §10.2's rules.

use std::time::Duration;

use openchef_runtime::BoxFuture;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::state::{Observation, Source};

/// The shortest time between two probe runs.
pub const MIN_INTERVAL: Duration = Duration::from_secs(30);
/// How many failed runs in a row mute the probe: a CLI that cannot answer is not started
/// again every few minutes.
const MUTE_AFTER: u32 = 3;
/// How long repeated failures mute the probe.
const MUTE_FOR: Duration = Duration::from_mins(30);

/// Asks a CLI for its usage and returns what it printed.
///
/// A boxed future keeps the trait object-safe so a prober can hold the real fetcher or a
/// test's fake alike.
pub trait Fetcher: Send + Sync {
    /// Fetches the body; stops early with [`Error::Cancelled`] when `cancel` fires.
    fn fetch(&self, cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<u8>, Error>>;
}

/// Turns an answer observed at a time into an observation. [`Error::ShapeChanged`] turns
/// the probe off; any other error fails this run only.
pub type Parser = fn(&[u8], OffsetDateTime) -> Result<Observation, Error>;

/// One L2 probe under §10.2's rules: a minimum interval, muting after
/// repeated failures, a kill switch, and self-disabling when the answer changes shape.
///
/// A plain state machine: the quota actor owns it and passes `now`, so there is no
/// clock and no lock here.
pub struct Prober {
    pool: String,
    name: String,
    fetcher: Box<dyn Fetcher>,
    parse: Parser,
    enabled: bool,
    /// The shape-change error that turned the probe off until restart.
    disabled: Option<Error>,
    last: Option<OffsetDateTime>,
    muted_until: Option<OffsetDateTime>,
    fails: u32,
}

impl Prober {
    /// A probe of `pool` called `name`, enabled.
    #[must_use]
    pub fn new(
        pool: impl Into<String>,
        name: impl Into<String>,
        fetcher: Box<dyn Fetcher>,
        parse: Parser,
    ) -> Self {
        Self {
            pool: pool.into(),
            name: name.into(),
            fetcher,
            parse,
            enabled: true,
            disabled: None,
            last: None,
            muted_until: None,
            fails: 0,
        }
    }

    /// The pool that receives the observations.
    #[must_use]
    pub fn pool(&self) -> &str {
        &self.pool
    }

    /// The probe's name ("claude", "codex").
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The kill switch (`openchef quota probes off`, config `quota.probes`). It does not
    /// revive a probe disabled by a shape change.
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    /// Whether the probe can run at `now` and, if not, why (for `openchef doctor`).
    /// The minimum interval is not reported: it only throttles manual refreshes.
    pub fn status(&self, now: OffsetDateTime) -> Result<(), Error> {
        if let Some(e) = &self.disabled {
            return Err(e.clone());
        }
        if !self.enabled {
            return Err(Error::Disabled);
        }
        match self.muted_until {
            Some(until) if now < until => Err(Error::Muted { until }),
            Some(_) | None => Ok(()),
        }
    }

    /// Performs the probe at `now` unless it is off, muted, or ran less than
    /// [`MIN_INTERVAL`] ago. Failed attempts count for the interval too.
    pub async fn run(
        &mut self,
        now: OffsetDateTime,
        cancel: CancellationToken,
    ) -> Result<Observation, Error> {
        self.status(now)?;
        if let Some(last) = self.last {
            let until = last + MIN_INTERVAL;
            if now < until {
                return Err(Error::Muted { until });
            }
        }
        self.last = Some(now);

        let answer = self.fetcher.fetch(cancel).await;
        let mut obs = match answer.and_then(|body| (self.parse)(&body, now)) {
            Ok(obs) => obs,
            Err(e) => {
                self.failed(&e, now);
                return Err(e);
            }
        };
        self.fails = 0;
        obs.pool.clone_from(&self.pool);
        obs.source = Source::Probe;
        Ok(obs)
    }

    fn failed(&mut self, e: &Error, now: OffsetDateTime) {
        match e {
            Error::ShapeChanged { .. } => self.disabled = Some(e.clone()),
            Error::Request { .. } => {
                self.fails += 1;
                if self.fails >= MUTE_AFTER {
                    self.muted_until = Some(now + MUTE_FOR);
                    self.fails = 0;
                }
            }
            Error::Muted { .. } | Error::Disabled | Error::Cancelled { .. } => {}
        }
    }
}
