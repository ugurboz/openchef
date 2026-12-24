//! The user's "I am away" switch (D-079): one state for the whole daemon, read when a
//! request comes in, so it reaches tasks that are already running. Kept in `away.json`
//! under the OpenChef home, so a daemon restart does not forget it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use tokio::sync::watch;

/// Whether the user is away, and whether new tasks start in the sandbox meanwhile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AwayState {
    /// The user is away: nothing asks them. Chef decides (D-136), what stays theirs is
    /// refused, questions get "the user is away".
    pub(crate) on: bool,
    /// New tasks start in the OS sandbox while away (the default).
    pub(crate) sandbox: bool,
}

impl Default for AwayState {
    fn default() -> Self {
        Self {
            on: false,
            sandbox: true,
        }
    }
}

/// The switch: its state, which requests that wait can watch, and the file that keeps it.
#[derive(Debug)]
pub(crate) struct Away {
    state: watch::Sender<AwayState>,
    /// When it last changed (unix milliseconds; the daemon's start counts): a user message
    /// older than this cannot change it again through Chef.
    changed_at: AtomicI64,
    file: Option<PathBuf>,
}

impl Away {
    /// The switch kept in `file`; off when the file is missing or unreadable (the
    /// safe side: the user is asked as usual).
    pub(crate) fn load(file: &Path) -> Self {
        let state = std::fs::read(file)
            .ok()
            .and_then(|b| serde_json::from_slice::<AwayState>(&b).ok())
            .unwrap_or_default();
        Self::with(state, Some(file.to_path_buf()))
    }

    /// A switch that is not kept anywhere.
    #[cfg(test)]
    pub(crate) fn in_memory(state: AwayState) -> Self {
        Self::with(state, None)
    }

    fn with(state: AwayState, file: Option<PathBuf>) -> Self {
        Self {
            state: watch::Sender::new(state),
            changed_at: AtomicI64::new(now()),
            file,
        }
    }

    /// The state now.
    pub(crate) fn state(&self) -> AwayState {
        *self.state.borrow()
    }

    /// Whether the user is away now.
    pub(crate) fn is_on(&self) -> bool {
        self.state.borrow().on
    }

    /// Ends once the user is away: at once when they are.
    pub(crate) async fn left(&self) {
        // It cannot close: `self` holds the sender.
        let mut state = self.state.subscribe();
        let _left = state.wait_for(|s| s.on).await;
    }

    /// Sets the switch and keeps it. The file is written first: a state the daemon
    /// cannot keep is not taken.
    ///
    /// # Errors
    ///
    /// When the file cannot be written.
    pub(crate) fn set(&self, state: AwayState) -> Result<AwayState, String> {
        if let Some(file) = &self.file {
            let body = serde_json::to_vec(&state).map_err(|e| e.to_string())?;
            let tmp = file.with_extension("json.tmp");
            std::fs::write(&tmp, body)
                .and_then(|()| std::fs::rename(&tmp, file))
                .map_err(|e| format!("keep the away switch in {}: {e}", file.display()))?;
        }
        self.changed_at.store(now(), Ordering::Release);
        let _before = self.state.send_replace(state);
        Ok(state)
    }

    /// When the switch last changed, in unix milliseconds.
    pub(crate) fn changed_at(&self) -> i64 {
        self.changed_at.load(Ordering::Acquire)
    }
}

fn now() -> i64 {
    i64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000)
        .unwrap_or(i64::MAX)
}

/// `at` in unix milliseconds, as [`Away::changed_at`] counts.
pub(crate) fn millis(at: time::OffsetDateTime) -> i64 {
    i64::try_from(at.unix_timestamp_nanos() / 1_000_000).unwrap_or(i64::MAX)
}

/// `away/get` and `away/set` over one switch.
pub(crate) fn away_methods(away: Arc<Away>) -> std::collections::HashMap<String, crate::Method> {
    let mut methods: std::collections::HashMap<String, crate::Method> =
        std::collections::HashMap::new();
    let get = Arc::clone(&away);
    methods.insert(
        openchef_api::METHOD_AWAY_GET.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let state = get.state();
            Box::pin(async move { crate::tasks::encode(&wire(state)) })
        }),
    );
    methods.insert(
        openchef_api::METHOD_AWAY_SET.into(),
        Arc::new(move |_conn, params, _cancel| {
            let away = Arc::clone(&away);
            Box::pin(async move {
                let p: openchef_api::AwayWire = crate::tasks::decode_required(params)?;
                let state = away
                    .set(AwayState {
                        on: p.on,
                        sandbox: p.sandbox,
                    })
                    .map_err(|e| openchef_api::rpc_error(openchef_api::CODE_TASK_INVALID, e))?;
                crate::tasks::encode(&wire(state))
            })
        }),
    );
    methods
}

const fn wire(s: AwayState) -> openchef_api::AwayWire {
    openchef_api::AwayWire {
        on: s.on,
        sandbox: s.sandbox,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D-079: the switch survives a restart; a missing or broken file means off.
    #[test]
    fn the_switch_is_kept_across_a_restart() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let file = dir.path().join("away.json");
        let away = Away::load(&file);
        assert_eq!(away.state(), AwayState::default());
        assert!(!away.is_on());
        let set = AwayState {
            on: true,
            sandbox: false,
        };
        away.set(set).unwrap_or_else(|e| panic!("{e}"));
        assert!(away.is_on());
        assert_eq!(Away::load(&file).state(), set);
        std::fs::write(&file, "not json").unwrap_or_else(|e| panic!("{e}"));
        assert!(!Away::load(&file).is_on(), "unreadable: off");
    }
}
