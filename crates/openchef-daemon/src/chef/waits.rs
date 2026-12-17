//! Requests that wait for the user (#172): in the office the user talks only to Chef,
//! so Chef says in the conversation that an agent waits, once per request, and once
//! more shortly before the request expires.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::time::Instant;

use openchef_core::{Approval, ApprovalStatus, TaskId};
use time::OffsetDateTime;

/// A request answered within this time (a watching TUI, `--yes`) is not worth a line.
pub(super) const TELL_AFTER: Duration = Duration::from_secs(30);
/// The reminder comes this long before the request expires.
pub(super) const REMIND_BEFORE: time::Duration = time::Duration::minutes(2);

struct Waiting {
    approval: Approval,
    since: Instant,
    told: bool,
    reminded: bool,
}

/// Chef's line about a waiting request, and whose it is: it goes to the request's own
/// conversation, not to every recent one (#465).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Due {
    /// The task that asks, if a worker asks.
    pub task: Option<TaskId>,
    /// The conversation of Chef's own request.
    pub conversation: Option<i64>,
    pub line: String,
}

/// The user's open requests, as Chef has heard of them.
#[derive(Default)]
pub(super) struct UserWaits(BTreeMap<i64, Waiting>);

impl UserWaits {
    /// A request was queued for the user; one routed to Chef first is Chef's own.
    pub(super) fn requested(&mut self, a: &Approval, now: Instant) {
        if a.chef || a.status != ApprovalStatus::Pending {
            return;
        }
        self.0.entry(a.id).or_insert_with(|| Waiting {
            approval: a.clone(),
            since: now,
            told: false,
            reminded: false,
        });
    }

    /// The request was settled; nothing more to say about it.
    pub(super) fn decided(&mut self, id: i64) {
        self.0.remove(&id);
    }

    /// Chef's lines due now, oldest request first. Expired requests are dropped.
    pub(super) fn due(&mut self, now: Instant, wall: OffsetDateTime) -> Vec<Due> {
        self.0.retain(|_, w| w.approval.expires_at > wall);
        let mut lines = Vec::new();
        for w in self.0.values_mut() {
            let a = &w.approval;
            let what = format!(
                "request {} ({}, task {}): {}",
                a.id,
                a.kind,
                a.on(),
                // The box shows all of it; the line only names it (live test 2026-12-08).
                super::view::short(&a.summary, 60)
            );
            let line = if !w.told && now.duration_since(w.since) >= TELL_AFTER {
                w.told = true;
                format!("{} waits for your answer on {what}", a.who())
            } else if w.told && !w.reminded && a.expires_at - wall <= REMIND_BEFORE {
                w.reminded = true;
                let minutes = (a.expires_at - wall).whole_minutes().max(1);
                format!(
                    "Reminder: {} still waits; {what} expires in about {minutes} min",
                    a.who()
                )
            } else {
                continue;
            };
            lines.push(Due {
                task: a.task_id.clone(),
                conversation: a.conversation,
                line,
            });
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use openchef_core::{ApprovalKind, TaskId};

    use super::*;

    fn approval(id: i64, chef: bool, expires_in: time::Duration, wall: OffsetDateTime) -> Approval {
        Approval {
            id,
            task_id: Some(TaskId::generate().unwrap_or_else(|e| panic!("{e}"))),
            conversation: None,
            agent: "gpt".into(),
            kind: ApprovalKind::Command,
            status: ApprovalStatus::Pending,
            tool: Some("Bash".into()),
            summary: "pytest -q".into(),
            options: Vec::new(),
            answer: None,
            decided_by: None,
            chef,
            resumed: false,
            held_until: None,
            about: None,
            runs: None,
            purpose: None,
            created_at: wall,
            expires_at: wall + expires_in,
            decided_at: None,
        }
    }

    /// #172: told once after a short wait, reminded once before expiry, silent after.
    #[test]
    fn a_waiting_request_is_told_once_and_reminded_once() {
        let (t0, wall) = (Instant::now(), OffsetDateTime::now_utc());
        let mut w = UserWaits::default();
        w.requested(&approval(7, false, time::Duration::minutes(10), wall), t0);
        assert!(
            w.due(t0 + Duration::from_secs(5), wall).is_empty(),
            "too early"
        );
        let told = w.due(t0 + TELL_AFTER, wall);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].task.is_some() && told[0].conversation.is_none());
        assert!(
            told[0]
                .line
                .starts_with("gpt waits for your answer on request 7"),
            "{told:?}"
        );
        assert_eq!(w.due(t0 + TELL_AFTER * 2, wall), Vec::<Due>::new(), "once");
        let late = wall + time::Duration::minutes(9);
        let reminded = w.due(t0 + TELL_AFTER * 3, late);
        assert!(
            reminded.len() == 1 && reminded[0].line.starts_with("Reminder: gpt still waits"),
            "{reminded:?}"
        );
        assert_eq!(
            w.due(t0 + TELL_AFTER * 4, late),
            Vec::<Due>::new(),
            "reminded once"
        );
        let gone = wall + time::Duration::minutes(11);
        assert_eq!(w.due(t0 + TELL_AFTER * 5, gone), Vec::<Due>::new());
        assert!(w.0.is_empty(), "an expired request is forgotten");
    }

    /// Settled in time, routed to Chef, or already settled: nothing to say.
    #[test]
    fn decided_chef_and_settled_requests_are_not_told() {
        let (t0, wall) = (Instant::now(), OffsetDateTime::now_utc());
        let mut w = UserWaits::default();
        w.requested(&approval(1, false, time::Duration::minutes(10), wall), t0);
        w.decided(1);
        w.requested(&approval(2, true, time::Duration::minutes(10), wall), t0);
        let mut settled = approval(3, false, time::Duration::minutes(10), wall);
        settled.status = ApprovalStatus::Allowed;
        w.requested(&settled, t0);
        assert_eq!(w.due(t0 + TELL_AFTER, wall), Vec::<Due>::new());
    }
}
