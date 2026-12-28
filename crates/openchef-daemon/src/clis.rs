//! `clis/check` (#575): every agent CLI as the daemon finds it, in the environment its
//! agents start in (#539), with each ACP agent's handshake, so the CLIs screen can say
//! whether Qwen Code is signed in before a task is given to it, and which CLI's last
//! turn failed for its account (#593, #594).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openchef_api::{CliFailureWire, ClisCheckWire, METHOD_CLIS_CHECK};
use openchef_config::AcpAgent;
use openchef_config::acp_registry::Found;
use openchef_engine::{Event, EventKind, Sink};
use openchef_runtime::linerpc::RpcError;
use openchef_runtime::{BoxFuture, EventBody, FailureKind};
use time::OffsetDateTime;

/// What `clis/check` runs: the system's check in the daemon, a fake one in tests.
pub type Check = Arc<dyn Fn() -> BoxFuture<'static, Result<ClisCheckWire, String>> + Send + Sync>;

/// How long each step of an ACP handshake may take, as in `doctor`.
const ACP_WAIT: Duration = Duration::from_secs(10);

/// How long an account failure keeps the router off its agent. The user may sign in or
/// change the plan meanwhile, and only another turn can tell.
const PASS_OVER: time::Duration = time::Duration::minutes(30);

/// `clis/check` against this machine's CLIs, with the account failures `failures`
/// holds.
pub(crate) fn system_methods(failures: Failures) -> HashMap<String, crate::Method> {
    check_methods(Arc::new(move || {
        let failures = failures.clone();
        Box::pin(async move {
            let mut wire = system_check().await?;
            wire.failed = failures.list();
            Ok(wire)
        })
    }))
}

/// The turns that failed for their CLI's account, the last one per CLI, model and
/// kind. A check cannot clear one: Codex's stored login and Qwen Code's handshake
/// pass while every prompt fails (#593). A turn on the CLI that works clears its
/// login failure, and the plan failure of the model it ran.
#[derive(Debug, Clone, Default)]
pub(crate) struct Failures(Arc<Mutex<Vec<Failed>>>);

/// One account failure and when its turn failed.
#[derive(Debug)]
struct Failed {
    failure: CliFailureWire,
    at: OffsetDateTime,
}

impl Failures {
    fn lock(&self) -> MutexGuard<'_, Vec<Failed>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a turn's failure on `cli`, if the account caused it.
    pub(crate) fn failed(
        &self,
        cli: &str,
        model: Option<&str>,
        kind: FailureKind,
        message: &str,
        at: OffsetDateTime,
    ) {
        let model = match kind {
            // A login is the whole CLI's, whatever model the turn ran.
            FailureKind::Auth => None,
            FailureKind::NotInPlan => model.map(str::to_owned),
            FailureKind::QuotaExhausted
            | FailureKind::RateLimited
            | FailureKind::ContextOverflow
            | FailureKind::Crashed
            | FailureKind::Timeout
            | FailureKind::Interrupted
            | FailureKind::Protocol
            | FailureKind::Unknown => return,
        };
        let mut all = self.lock();
        all.retain(|Failed { failure: f, .. }| {
            !(f.cli == cli && f.kind == kind && f.model == model)
        });
        all.push(Failed {
            failure: CliFailureWire {
                cli: cli.to_owned(),
                model,
                kind,
                message: message.to_owned(),
            },
            at,
        });
    }

    /// A turn on `cli` running `model` worked.
    pub(crate) fn worked(&self, cli: &str, model: Option<&str>) {
        self.lock().retain(|Failed { failure: f, .. }| {
            f.cli != cli || (f.kind == FailureKind::NotInPlan && f.model.as_deref() != model)
        });
    }

    /// Every failure that stands, oldest first.
    #[must_use]
    pub(crate) fn list(&self) -> Vec<CliFailureWire> {
        self.lock().iter().map(|f| f.failure.clone()).collect()
    }

    /// The failures that stand, for Chef's `list_models`: without them it chooses the same
    /// model for the next task, which fails at once. Not the CLI's own words, which are
    /// no instruction to Chef.
    #[must_use]
    pub(crate) fn described(&self) -> String {
        let mut out = String::new();
        for f in self.list() {
            if out.is_empty() {
                out.push_str(
                    "Refused by the user's account, so a task there fails at once. Choose \
                     another until the user says they signed in or changed the plan:\n",
                );
            }
            let (model, why) = if f.kind == FailureKind::Auth {
                ("every model", "not signed in")
            } else {
                let model = f.model.as_deref().unwrap_or("its default model");
                (model, "not in the account's plan")
            };
            for part in ["- ", &f.cli, " with ", model, ": ", why, "\n"] {
                out.push_str(part);
            }
        }
        out
    }

    /// Whether the account refused a turn of `model` on `cli` shortly before `now`, so
    /// that the next one would most likely fail as well.
    #[must_use]
    pub(crate) fn refuses(&self, cli: &str, model: Option<&str>, now: OffsetDateTime) -> bool {
        self.lock().iter().any(|Failed { failure: f, at }| {
            f.cli == cli
                && (f.kind == FailureKind::Auth || f.model.as_deref() == model)
                && now - *at < PASS_OVER
        })
    }
}

/// Feeds [`Failures`] from the engine's agent turns.
pub(crate) struct FailureTap {
    /// The record.
    pub(crate) failures: Failures,
    /// Each agent's CLI: a runtime, or an ACP agent's id.
    pub(crate) cli_of: BTreeMap<String, String>,
}

impl FailureTap {
    /// The tap for `cfg`'s agents.
    #[must_use]
    pub(crate) fn new(failures: Failures, cfg: &openchef_config::Config) -> Self {
        Self {
            failures,
            cli_of: cli_of(cfg),
        }
    }
}

/// The CLI each of `cfg`'s agents runs on: its runtime, or its ACP agent's id.
pub(crate) fn cli_of(cfg: &openchef_config::Config) -> BTreeMap<String, String> {
    cfg.agents
        .iter()
        .map(|(name, a)| {
            let cli = a
                .acp
                .as_ref()
                .map_or_else(|| a.runtime.as_str().to_owned(), |c| c.id.clone());
            (name.clone(), cli)
        })
        .collect()
}

impl Sink for FailureTap {
    fn publish(&self, ev: Event) {
        if ev.kind != EventKind::Agent {
            return;
        }
        let (Some(name), Some(r)) = (&ev.agent, &ev.runtime) else {
            return;
        };
        let Some(cli) = self.cli_of.get(name) else {
            return;
        };
        // The model the attempt ran: a pin may run another than the agent's own (#632).
        let model = ev.model.as_deref();
        match &r.body {
            EventBody::TurnCompleted(_) => self.failures.worked(cli, model),
            EventBody::TurnFailed(f) => self.failures.failed(cli, model, f.kind, &f.message, ev.at),
            EventBody::Text(_)
            | EventBody::ToolCall(_)
            | EventBody::ToolResult(_)
            | EventBody::Quota(_) => {}
        }
    }
}

/// `clis/check` answered by `check`. Each call runs in its own task, so the
/// connection's other calls are answered meanwhile (#581, #582).
pub fn check_methods(check: Check) -> HashMap<String, crate::Method> {
    let mut methods: HashMap<String, crate::Method> = HashMap::new();
    methods.insert(
        METHOD_CLIS_CHECK.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let check = Arc::clone(&check);
            Box::pin(async move {
                let wire = check().await.map_err(RpcError::server)?;
                crate::tasks::encode(&wire)
            })
        }),
    );
    methods
}

/// The native CLIs' version and sign-in commands, then every ACP agent's handshake.
async fn system_check() -> Result<ClisCheckWire, String> {
    let (native, found) = tokio::task::spawn_blocking(|| {
        let detector = openchef_config::Detector::system();
        // An embedded registry that does not parse lists no ACP agent; the CLIs
        // OpenChef drives itself are still checked.
        let registry = openchef_config::acp_registry::embedded().unwrap_or_default();
        (detector.detect(), detector.acp_agents(&registry))
    })
    .await
    .map_err(|e| format!("the check stopped: {e}"))?;
    Ok(ClisCheckWire {
        native,
        acp: check_acp(found, ACP_WAIT).await,
        failed: Vec::new(),
    })
}

/// Shakes hands with every agent at once, in the order found: one that hangs costs
/// `wait` per step, and holds up no other.
pub async fn check_acp(found: Vec<Found>, wait: Duration) -> Vec<AcpAgent> {
    let mut checks = tokio::task::JoinSet::new();
    let mut out: Vec<AcpAgent> = Vec::with_capacity(found.len());
    for (i, f) in found.into_iter().enumerate() {
        out.push(AcpAgent::found(f.clone()));
        drop(checks.spawn(async move { (i, AcpAgent::check(f, wait).await) }));
    }
    while let Some(done) = checks.join_next().await {
        match done {
            Ok((i, checked)) => {
                if let Some(slot) = out.get_mut(i) {
                    *slot = checked;
                }
            }
            // The agent keeps its row: a check that panicked says nothing of it, and
            // the screen shows it as not checked.
            Err(e) => eprintln_note(&format!("daemon: an ACP check stopped: {e}")),
        }
    }
    out
}

/// Operational messages go to the daemon log (its stderr is redirected there).
pub(crate) fn eprintln_note(message: &str) {
    use std::io::Write as _;
    // The log is best effort: a failed write must not take the daemon down.
    let _logged = writeln!(std::io::stderr(), "{message}");
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use openchef_engine::{Event, EventKind, Sink};
    use openchef_runtime::{EventBody, Failure, FailureKind, TurnResult, Usage};

    use super::{FailureTap, Failures};

    /// A turn of `agent`, whose attempt runs `model`.
    fn turn(agent: &str, model: Option<&str>, body: EventBody) -> Event {
        let task = openchef_core::TaskId::generate().unwrap();
        let mut ev = Event::new(&task, time::OffsetDateTime::UNIX_EPOCH, EventKind::Agent);
        ev.agent = Some(agent.into());
        ev.model = model.map(str::to_owned);
        ev.runtime = Some(openchef_runtime::Event::now(body));
        ev
    }

    fn failed(kind: FailureKind, message: &str) -> EventBody {
        EventBody::TurnFailed(Failure::new(kind, message))
    }

    /// #593, #594: an account failure stands until a turn on the CLI works; a plan
    /// failure only until its own model works. The model is the one the attempt ran,
    /// a pin's for an agent with none of its own (#632).
    #[test]
    fn an_account_failure_stands_until_a_turn_works() {
        let failures = Failures::default();
        let tap = FailureTap {
            failures: failures.clone(),
            cli_of: [
                ("gpt".to_owned(), "codex".to_owned()),
                ("qwen".to_owned(), "qwen-code".to_owned()),
            ]
            .into(),
        };
        tap.publish(turn(
            "gpt",
            None,
            failed(FailureKind::Auth, "token could not be refreshed"),
        ));
        tap.publish(turn(
            "qwen",
            Some("coder"),
            failed(FailureKind::NotInPlan, "404 unavailable for free"),
        ));
        tap.publish(turn("gpt", None, failed(FailureKind::RateLimited, "429")));
        tap.publish(turn(
            "nobody",
            None,
            failed(FailureKind::Auth, "unknown agent"),
        ));
        let clis: Vec<_> = failures
            .list()
            .into_iter()
            .map(|f| (f.cli, f.model, f.kind))
            .collect();
        assert_eq!(
            clis,
            [
                ("codex".to_owned(), None, FailureKind::Auth),
                (
                    "qwen-code".to_owned(),
                    Some("coder".to_owned()),
                    FailureKind::NotInPlan
                ),
            ]
        );
        let done = || {
            EventBody::TurnCompleted(TurnResult {
                final_text: "done".into(),
                structured: None,
                usage: Usage::default(),
                denials: 0,
                models: Vec::new(),
                duration: std::time::Duration::ZERO,
                context_tokens: None,
            })
        };
        tap.publish(turn("qwen", Some("max"), done()));
        assert_eq!(
            failures.list().len(),
            2,
            "another model works: coder still is not in the plan"
        );
        tap.publish(turn("qwen", Some("coder"), done()));
        tap.publish(turn("gpt", None, done()));
        assert_eq!(failures.list(), Vec::new());
    }
}
