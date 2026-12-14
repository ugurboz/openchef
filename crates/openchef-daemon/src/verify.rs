//! Who lets a verification command an agent wrote run (#206): the task's policy and the
//! risk classes, and for a critical one Chef, who stands in for the user (D-094).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use openchef_core::{ApprovalKind, ApprovalStatus, Task};
use openchef_engine::CheckVerify;
use openchef_engine::service::AskRequest;
use openchef_permissions::Classes;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::approver::Queue;
use crate::away::Away;
use crate::policy::{Policies, VerifyCheck};

/// Who the request names as asking: OpenChef runs the command, not an agent session.
const ASKER: &str = "verification";

/// What a request Chef leaves undecided is settled with while nobody watches.
const DEFERRED: &str = "Chef did not decide the verification command and the user is away.";

/// What the queue keeps for audit, as for an agent's request.
#[derive(Serialize)]
struct Audit<'a> {
    command: &'a str,
    reason: &'a str,
}

/// Checks a pipeline's verification commands with the task's policy and the risk
/// classes; a critical one the user does not keep for themselves waits for Chef, and
/// for the user if Chef does not decide while they watch (D-094).
pub(crate) fn check(
    policies: &Policies,
    classes: &Classes,
    queue: Arc<dyn Queue>,
    chef_ready: Arc<AtomicBool>,
    away: Arc<Away>,
) -> CheckVerify {
    let (policies, classes) = (policies.clone(), classes.clone());
    Arc::new(move |t: &Task, command: &str, cancel: &CancellationToken| {
        let why = match policies.check_verify(t, &classes, command) {
            VerifyCheck::Run => return Box::pin(async { Ok(()) }),
            VerifyCheck::Refuse(why) => return Box::pin(async move { Err(why) }),
            VerifyCheck::AskChef(why) => why,
        };
        if !chef_ready.load(Ordering::Relaxed) {
            return Box::pin(
                async move { Err(format!("{why}, and Chef is not working to decide it")) },
            );
        }
        // Serializing plain data cannot fail; without the audit copy Chef still sees
        // the command it decides on.
        let raw = serde_json::to_string(&Audit {
            command,
            reason: &why,
        })
        .ok();
        let asked = queue.ask(
            AskRequest {
                task: Some(t.id.clone()),
                conversation: None,
                agent: ASKER.to_owned(),
                kind: ApprovalKind::Command,
                tool: Some("Bash".to_owned()),
                summary: command.to_owned(),
                options: Vec::new(),
                raw,
                chef: true,
                undecided: (t.unattended || away.is_on()).then(|| DEFERRED.to_owned()),
            },
            cancel.clone(),
        );
        Box::pin(async move {
            match asked.await {
                Ok(got) if got.status == ApprovalStatus::Allowed => Ok(()),
                Ok(got) => Err(match got.answer.filter(|a| !a.trim().is_empty()) {
                    Some(answer) => format!("{why}; it was {}: {answer}", got.status),
                    None => format!("{why}; it was {}", got.status),
                }),
                Err(e) => Err(format!("{why}; asking Chef failed: {e}")),
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use openchef_core::{ApprovalKind, ApprovalStatus, PermissionMode};
    use openchef_permissions::Classes;
    use tokio_util::sync::CancellationToken;

    use crate::approver::tests::FakeQueue;
    use crate::away::{Away, AwayState};
    use crate::policy::tests::{test_policies, test_task};

    fn away(on: bool) -> Arc<Away> {
        Arc::new(Away::in_memory(AwayState {
            on,
            ..AwayState::default()
        }))
    }

    /// D-094: a critical verification command goes to Chef instead of being refused;
    /// Chef's allow runs it, a deny does not, and a routine one never asks.
    #[tokio::test]
    async fn a_critical_verification_command_is_chefs_to_decide() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (pols, ws) = test_policies(dir.path(), "");
        let t = test_task(&ws, PermissionMode::AcceptEdits);
        let ready = Arc::new(AtomicBool::new(true));
        let cancel = CancellationToken::new();

        let allows = FakeQueue::with(ApprovalStatus::Allowed, None);
        let check = super::check(
            &pols,
            &Classes::default(),
            allows.clone(),
            Arc::clone(&ready),
            away(false),
        );
        assert_eq!(check(&t, "python3 cart.py", &cancel).await, Ok(()));
        assert_eq!(check(&t, "cargo test", &cancel).await, Ok(()));
        let asked = allows.asked();
        assert_eq!(asked.len(), 1, "a routine command asked: {asked:?}");
        assert_eq!(asked[0].summary, "python3 cart.py");
        assert_eq!(asked[0].kind, ApprovalKind::Command);
        assert!(asked[0].chef);
        assert_eq!(asked[0].undecided, None, "the user watches");

        let denies = FakeQueue::with(ApprovalStatus::Denied, Some("not needed"));
        let check = super::check(
            &pols,
            &Classes::default(),
            denies.clone(),
            Arc::clone(&ready),
            away(true),
        );
        let refused = check(&t, "python3 cart.py", &cancel).await.unwrap_err();
        assert!(refused.contains("denied: not needed"), "{refused}");
        assert!(denies.asked()[0].undecided.is_some(), "the user is away");
        // What stays the user's is refused without asking Chef.
        assert!(check(&t, "sudo make install", &cancel).await.is_err());
        assert_eq!(denies.asked().len(), 1);
    }

    /// Without a working Chef nobody decides, so the command is refused as before.
    #[tokio::test]
    async fn no_chef_refuses_a_critical_verification_command() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let (pols, ws) = test_policies(dir.path(), "");
        let t = test_task(&ws, PermissionMode::AcceptEdits);
        let queue = FakeQueue::with(ApprovalStatus::Allowed, None);
        let check = super::check(
            &pols,
            &Classes::default(),
            queue.clone(),
            Arc::new(AtomicBool::new(false)),
            away(false),
        );
        let refused = check(&t, "python3 cart.py", &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(refused.contains("Chef is not working"), "{refused}");
        assert_eq!(queue.asked(), []);
    }
}
