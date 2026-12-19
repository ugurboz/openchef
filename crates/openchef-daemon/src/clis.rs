//! `clis/check` (#575): every agent CLI as the daemon finds it, in the environment its
//! agents start in (#539), with each ACP agent's handshake, so the CLIs screen can say
//! whether Qwen Code is signed in before a task is given to it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use openchef_api::{ClisCheckWire, METHOD_CLIS_CHECK};
use openchef_config::AcpAgent;
use openchef_config::acp_registry::Found;
use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::RpcError;

/// What `clis/check` runs: the system's check in the daemon, a fake one in tests.
pub type Check = Arc<dyn Fn() -> BoxFuture<'static, Result<ClisCheckWire, String>> + Send + Sync>;

/// How long each step of an ACP handshake may take, as in `doctor`.
const ACP_WAIT: Duration = Duration::from_secs(10);

/// `clis/check` against this machine's CLIs.
pub(crate) fn system_methods() -> HashMap<String, crate::Method> {
    check_methods(Arc::new(|| Box::pin(system_check())))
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
fn eprintln_note(message: &str) {
    use std::io::Write as _;
    // The log is best effort: a failed write must not take the daemon down.
    let _logged = writeln!(std::io::stderr(), "{message}");
}
