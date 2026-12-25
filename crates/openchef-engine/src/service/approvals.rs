//! The approval queue's in-memory half (§9.2, D-022), ported from Go
//! `internal/service/approvals.go`: who waits for which request. The store holds the
//! requests themselves, so they survive the daemon and `openchef approvals` lists them.

use std::sync::Arc;
use std::time::Duration;

use openchef_core::{Approval, ApprovalKind, ApprovalStatus, DecidedBy, Decision, Task, TaskId};
use openchef_store::{ApprovalFilter, NewApproval};
use time::OffsetDateTime;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{Error, Inner, Service};
use crate::events::{Event, EventKind};

/// Settles requests a previous daemon left pending (D-022).
const RESTART_REASON: &str = "The daemon restarted while this request was waiting; the agent asks again if it still needs it.";

/// Shows the user a desktop notification: title, body. Best effort, never blocks.
pub type Notify = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// How long the user may stop a request Chef allows on `task`; zero holds nothing
/// (D-068).
pub type OverruleWindow = Arc<dyn Fn(&Task) -> Duration + Send + Sync>;

/// What the agent is told, and the request records, when the user stops a request Chef
/// allowed (D-068).
pub const OVERRULED: &str = "the user overruled Chef";

/// A request Chef allowed, held for the user until `until` (D-068).
pub(super) struct Held {
    until: OffsetDateTime,
    /// Chef's answer, written when the hold ends and the request runs.
    answer: Option<String>,
}

/// One thing an agent wants from the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest {
    /// The task asking; `None` for Chef's own request (D-089).
    pub task: Option<TaskId>,
    /// The conversation Chef's own request belongs to (D-089); `None` for a task's.
    pub conversation: Option<i64>,
    /// The agent asking.
    pub agent: String,
    /// What is asked.
    pub kind: ApprovalKind,
    /// The tool in Claude Code vocabulary.
    pub tool: Option<String>,
    /// What the user decides on, never shortened: people approve exactly what runs.
    pub summary: String,
    /// A question's suggested answers.
    pub options: Vec<String>,
    /// The normalized runtime request as JSON, kept for audit.
    pub raw: Option<String>,
    /// Chef decides first; the user gets it after the service's Chef window (D-046).
    pub chef: bool,
    /// Set while nobody watches (D-094): a request Chef leaves undecided, or that Chef
    /// cannot take any more, is deferred with this answer instead of going to the user.
    pub undecided: Option<String>,
}

/// A request Chef left undecided while nobody watches (D-094): it waits for the user
/// in the deferred list, and the agent reads `answer`.
const fn deferred(answer: String) -> Decision {
    Decision {
        status: ApprovalStatus::Deferred,
        answer: Some(answer),
        decided_by: DecidedBy::Unattended,
    }
}

/// Removes a waiter however `ask` ends.
struct Waiting<'a> {
    inner: &'a Inner,
    id: i64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        drop(self.inner.state().waiting.remove(&self.id));
    }
}

impl Service {
    /// Queues `req` and waits until the user settles it, it expires (§9.2: then a
    /// permission is denied), `cancel` fires (the agent stopped waiting: the request is
    /// withdrawn) or the service stops (left pending; the next start expires it).
    /// Returns the settled request.
    ///
    /// # Errors
    ///
    /// [`Error::Withdrawn`] after `cancel`; [`Error::Stopping`]; store failures.
    pub async fn ask(
        &self,
        req: AskRequest,
        cancel: &CancellationToken,
    ) -> Result<Approval, Error> {
        let inner = &self.inner;
        let mut undecided = req.undecided.clone();
        // Subscribed before the request exists: Chef stopping at any point after this
        // hands it to the user (a later subscription could miss that).
        let mut gone = inner.chef_gone.subscribe();
        let announcing = inner.announce.lock().await;
        let a = inner
            .store
            .create_approval(NewApproval {
                task_id: req.task,
                conversation: req.conversation,
                agent: req.agent,
                kind: req.kind,
                tool: req.tool,
                summary: req.summary,
                options: req.options,
                request: req.raw,
                expires_at: Some(inner.now() + inner.approval_timeout),
                chef: req.chef,
            })
            .await?;
        let (tx, rx) = oneshot::channel();
        drop(inner.state().waiting.insert(a.id, tx));
        let _waiting = Waiting { inner, id: a.id };
        inner.approval_event(EventKind::ApprovalRequested, &a);
        drop(announcing);
        // `announce` keeps decisions out until the waiter exists and the request is
        // announced; reading the store again still guards a decision written by a
        // path that does not take it (defence in depth: `settle` writes the store
        // before it looks for the waiter).
        let current = inner.store.approval(a.id).await?;
        if current.status != ApprovalStatus::Pending {
            return Ok(current);
        }
        if !a.chef {
            inner.call_user(&a);
        }
        let wait = Duration::try_from(a.expires_at - inner.now()).unwrap_or(Duration::ZERO);
        let expiry = tokio::time::sleep(wait);
        let handover = tokio::time::sleep(inner.chef_window);
        tokio::pin!(expiry, handover, rx);
        let mut with_chef = a.chef;
        let settle = loop {
            tokio::select! {
                got = &mut rx => match got {
                    Ok(got) => return Ok(got),
                    Err(_) => return Err(Error::Stopping), // the waiter map was dropped
                },
                // Chef did not decide in time, or stopped deciding: the user's now, or
                // deferred for them when nobody watches (D-094).
                () = &mut handover, if with_chef => {
                    with_chef = false;
                    // What Chef allowed in time only waits for the user's window (D-068).
                    let held = inner.state().held.contains_key(&a.id);
                    if let Some(answer) = undecided.take().filter(|_| !held) {
                        break deferred(answer);
                    }
                    self.hand_over(a.id).await?;
                }
                Ok(()) = gone.changed(), if with_chef => {
                    with_chef = false;
                    // What Chef allowed in time only waits for the user's window (D-068).
                    let held = inner.state().held.contains_key(&a.id);
                    if let Some(answer) = undecided.take().filter(|_| !held) {
                        break deferred(answer);
                    }
                    self.hand_over(a.id).await?;
                }
                () = &mut expiry => break Decision {
                    status: ApprovalStatus::Expired,
                    answer: Some(format!("No one answered within {}.", minutes(inner.approval_timeout))),
                    decided_by: DecidedBy::Timeout,
                },
                () = cancel.cancelled() => break Decision {
                    status: ApprovalStatus::Withdrawn,
                    answer: Some("The agent stopped waiting.".to_owned()),
                    decided_by: DecidedBy::Daemon,
                },
                () = inner.life.cancelled() => return Err(Error::Stopping),
            }
        };
        let withdrawn = settle.status == ApprovalStatus::Withdrawn;
        match self.settle(a.id, settle).await {
            // The user answered at the same moment; their answer stands.
            Err(Error::Settled { .. }) => Ok(inner.store.approval(a.id).await?),
            Err(e) => Err(e),
            Ok(_) if withdrawn => Err(Error::Withdrawn(a.id)),
            Ok(got) => Ok(got),
        }
    }

    /// One request, settled or not.
    ///
    /// # Errors
    ///
    /// Store failures, not-found included.
    pub async fn approval(&self, id: i64) -> Result<Approval, Error> {
        Ok(self.inner.store.approval(id).await?)
    }

    /// Settles a pending request for the user.
    ///
    /// # Errors
    ///
    /// [`Error::Settled`] when it was settled already; [`Error::Invalid`] when the
    /// decision does not fit the request; store failures.
    pub async fn decide(
        &self,
        id: i64,
        status: ApprovalStatus,
        answer: Option<String>,
    ) -> Result<Approval, Error> {
        self.decide_as(id, status, answer, DecidedBy::User).await
    }

    /// Settles a pending request for `by`. Chef (D-046) settles only a request still
    /// routed to it: one handed to the user is theirs, checked under the same lock the
    /// handover takes.
    ///
    /// # Errors
    ///
    /// As [`Service::decide`]; [`Error::Invalid`] when Chef decides a request that is
    /// not (or no longer) its own.
    pub async fn decide_as(
        &self,
        id: i64,
        status: ApprovalStatus,
        answer: Option<String>,
        by: DecidedBy,
    ) -> Result<Approval, Error> {
        let d = Decision {
            status,
            answer,
            decided_by: by,
        };
        let announcing = self.inner.announce.lock().await;
        if by != DecidedBy::Chef {
            let ends_hold = matches!(status, ApprovalStatus::Allowed | ApprovalStatus::Denied);
            let held = ends_hold
                .then(|| self.inner.state().held.remove(&id))
                .flatten();
            return match held {
                Some(h) => self.end_hold(id, h, d, announcing).await,
                None => self.settle_locked(id, d, announcing).await,
            };
        }
        let a = self.inner.store.approval(id).await?;
        if !a.chef {
            return Err(Error::Invalid(format!(
                "request {id} is not Chef's to decide: the user decides it"
            )));
        }
        if a.status != ApprovalStatus::Pending {
            return Err(Error::Settled {
                id,
                status: a.status,
            });
        }
        if self.inner.state().held.contains_key(&id) {
            // Chef's decision is made; only the user can change it now.
            return Err(Error::Settled {
                id,
                status: ApprovalStatus::Allowed,
            });
        }
        if status == ApprovalStatus::Allowed
            && let Some(task) = &a.task_id
        {
            let window = self.overrule_window(task).await?;
            if !window.is_zero() {
                return Ok(self.hold(a, d.answer, window));
            }
        }
        self.settle_locked(id, d, announcing).await
    }

    /// Sets how long the user may stop what Chef allows (D-068). The composition root
    /// calls it once; a second call keeps the first.
    pub fn set_overrule_window(&self, window: OverruleWindow) {
        // Only the composition root sets it, once.
        let _first = self.inner.overrule.set(window);
    }

    async fn overrule_window(&self, task: &TaskId) -> Result<Duration, Error> {
        let Some(window) = self.inner.overrule.get() else {
            return Ok(Duration::ZERO);
        };
        Ok(window(&self.inner.store.task(task).await?))
    }

    /// Holds Chef's "allow" for `window` (D-068): the request stays pending, and runs
    /// when the window ends unless the user stops it first. Returns it as the user
    /// sees it meanwhile.
    fn hold(&self, mut a: Approval, answer: Option<String>, window: Duration) -> Approval {
        let until = self.inner.now() + window;
        let held = Held {
            until,
            answer: answer.clone(),
        };
        drop(self.inner.state().held.insert(a.id, held));
        let (s, id) = (self.clone(), a.id);
        drop(self.inner.tracker.spawn(async move {
            tokio::select! {
                () = tokio::time::sleep(window) => s.release_held(id).await,
                () = s.inner.life.cancelled() => {}
            }
        }));
        a.held_until = Some(until);
        a.answer = answer;
        a
    }

    /// The window ended: what Chef allowed runs, unless the user acted meanwhile.
    async fn release_held(&self, id: i64) {
        let announcing = self.inner.announce.lock().await;
        let Some(h) = self.inner.state().held.remove(&id) else {
            return;
        };
        let d = Decision {
            status: ApprovalStatus::Allowed,
            answer: h.answer,
            decided_by: DecidedBy::Chef,
        };
        // Settled meanwhile (expired, withdrawn) needs nothing; after a store failure
        // the request stays pending and expires as any other.
        let _settled = self.settle_locked(id, d, announcing).await;
    }

    /// The user answered a held request: "allow" runs it now as Chef decided, "deny"
    /// overrules Chef, which its record and its next digest show (D-068).
    async fn end_hold(
        &self,
        id: i64,
        h: Held,
        d: Decision,
        announcing: tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<Approval, Error> {
        if d.status == ApprovalStatus::Allowed {
            let run = Decision {
                answer: h.answer,
                decided_by: DecidedBy::Chef,
                ..d
            };
            return self.settle_locked(id, run, announcing).await;
        }
        let answer = match d.answer {
            Some(text) => format!("{OVERRULED}: {text}"),
            None => OVERRULED.to_owned(),
        };
        let overruled = Decision {
            answer: Some(answer),
            ..d
        };
        let got = self.settle_locked(id, overruled, announcing).await?;
        let why = h.answer.as_deref().unwrap_or_default();
        let why = why.strip_prefix("Chef: ").unwrap_or(why);
        // Chef only ever holds a task's request (D-068).
        if let Some(task) = &got.task_id {
            self.chef_action(
                task,
                "chef",
                "approve",
                &format!("request {id}: {why}; overruled by the user"),
            )
            .await?;
        }
        Ok(got)
    }

    /// Every request now waiting for Chef goes to the user at once: Chef was turned
    /// off or cannot work (D-046).
    pub fn release_chef_all(&self) {
        self.inner.chef_gone.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Hands a request Chef has not decided to the user, unless it was settled. Chef
    /// does this itself for a request it may not refuse (#246).
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn hand_over(&self, id: i64) -> Result<(), Error> {
        let _announcing = self.inner.announce.lock().await;
        if self.inner.state().held.contains_key(&id) {
            return Ok(()); // Chef decided in time; the hold settles it (D-068)
        }
        if let Some(released) = self.inner.store.release_chef(id).await? {
            self.inner
                .approval_event(EventKind::ApprovalRequested, &released);
            self.inner.call_user(&released);
        }
        Ok(())
    }

    /// Writes the decision, wakes the waiter and tells the task's viewers.
    async fn settle(&self, id: i64, d: Decision) -> Result<Approval, Error> {
        let announcing = self.inner.announce.lock().await;
        self.settle_locked(id, d, announcing).await
    }

    /// [`Service::settle`] with `announce` held by the caller.
    async fn settle_locked(
        &self,
        id: i64,
        d: Decision,
        _announcing: tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<Approval, Error> {
        let got = match self.inner.store.decide_approval(id, d).await {
            Ok(got) => got,
            Err(openchef_store::Error::Conflict { got, .. }) => {
                let status = got
                    .parse()
                    .map_err(|e: openchef_core::Error| Error::Invalid(e.to_string()))?;
                return Err(Error::Settled { id, status });
            }
            Err(openchef_store::Error::Domain(e)) => return Err(Error::Invalid(e.to_string())),
            Err(e) => return Err(e.into()),
        };
        drop(self.inner.state().held.remove(&id)); // settled: nothing is held any more
        if let Some(tx) = self.inner.state().waiting.remove(&id) {
            // The waiter may have stopped waiting at this moment; it then reads the store.
            let _sent = tx.send(got.clone());
        }
        self.inner.approval_event(EventKind::ApprovalDecided, &got);
        Ok(got)
    }

    /// Records a request OpenChef settled without the user (unattended mode, D-044):
    /// an allowed routine request, an "away" answer, or a deferred critical request,
    /// which keeps the asking agent's running attempt so approving it can resume that
    /// work (R7.2). Viewers see it requested and decided, in that order (#71).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when the decision does not fit the request; store failures.
    pub async fn record(&self, req: AskRequest, decision: Decision) -> Result<Approval, Error> {
        let inner = &self.inner;
        let deferred = decision.status == ApprovalStatus::Deferred;
        let attempt = if let Some(task) = req.task.as_ref().filter(|_| deferred) {
            inner
                .store
                .attempts(task)
                .await?
                .into_iter()
                .rev()
                .find(|a| a.agent == req.agent && a.status == openchef_core::AttemptStatus::Running)
                .map(|a| a.id)
        } else {
            None
        };
        let _announcing = inner.announce.lock().await;
        let new = NewApproval {
            task_id: req.task,
            conversation: req.conversation,
            agent: req.agent,
            kind: req.kind,
            tool: req.tool,
            summary: req.summary,
            options: req.options,
            request: req.raw,
            expires_at: None,
            chef: false,
        };
        let got = match inner.store.record_approval(new, decision, attempt).await {
            Ok(got) => got,
            Err(openchef_store::Error::Domain(e)) => return Err(Error::Invalid(e.to_string())),
            Err(e) => return Err(e.into()),
        };
        let mut asked = got.clone();
        asked.status = ApprovalStatus::Pending;
        asked.answer = None;
        asked.decided_by = None;
        asked.decided_at = None;
        inner.approval_event(EventKind::ApprovalRequested, &asked);
        inner.approval_event(EventKind::ApprovalDecided, &got);
        Ok(got)
    }

    /// Rejects a deferred request for the user (`openchef deferred reject`, D-044).
    ///
    /// # Errors
    ///
    /// [`Error::Settled`] when it is not deferred; store failures.
    pub async fn reject_deferred(
        &self,
        id: i64,
        reason: Option<String>,
    ) -> Result<Approval, Error> {
        let _announcing = self.inner.announce.lock().await;
        let got = match self.inner.store.reject_deferred(id, reason).await {
            Ok(got) => got,
            Err(openchef_store::Error::Conflict { got, .. }) => {
                let status = got
                    .parse()
                    .map_err(|e: openchef_core::Error| Error::Invalid(e.to_string()))?;
                return Err(Error::Settled { id, status });
            }
            Err(e) => return Err(e.into()),
        };
        self.inner.approval_event(EventKind::ApprovalDecided, &got);
        Ok(got)
    }

    /// Approves a deferred request for the user (`openchef deferred approve`, R7.2,
    /// D-052): the agent that asked completes the deferred part in a deferred turn, the
    /// step is verified again and the work committed, and the task returns to its
    /// status. Only for a task that has stopped.
    ///
    /// # Errors
    ///
    /// [`Error::Settled`] when the request is not deferred (approved or rejected
    /// already); [`Error::Invalid`] while its task is active or finishing another
    /// deferred request, or while another task works in its folder; store failures.
    pub async fn approve_deferred(&self, id: i64) -> Result<Approval, Error> {
        // Another task may work in this one's folder by now: a done task holds none.
        let _folder = match self.inner.store.approval(id).await?.task_id {
            Some(tid) => {
                let t = self.inner.store.task(&tid).await?;
                if t.workspace == openchef_core::Workspace::Git {
                    None
                } else {
                    Some(self.inner.folder_for(&tid, &t.repo_root).await?)
                }
            }
            None => None,
        };
        let announcing = self.inner.announce.lock().await;
        let r = match self.inner.store.approve_deferred(id).await {
            Ok(r) => r,
            Err(openchef_store::Error::Conflict {
                entity: "approval",
                got,
                ..
            }) => {
                let status = got
                    .parse()
                    .map_err(|e: openchef_core::Error| Error::Invalid(e.to_string()))?;
                return Err(Error::Settled { id, status });
            }
            Err(openchef_store::Error::Conflict { key, got, .. })
                if got == openchef_core::TaskStatus::Cancelled.as_str() =>
            {
                return Err(Error::Invalid(format!(
                    "task {key} was cancelled; its deferred requests can only be rejected"
                )));
            }
            Err(openchef_store::Error::Conflict { key, got, .. }) => {
                return Err(Error::Invalid(format!(
                    "task {key} is {got}; approve after the task stops"
                )));
            }
            Err(e) => return Err(e.into()),
        };
        self.inner
            .approval_event(EventKind::ApprovalDecided, &r.approval);
        drop(announcing);
        let Some(task) = r.approval.task_id.clone() else {
            return Err(Error::Invalid(format!("request {id} has no task")));
        };
        self.inner.status_event(
            &task,
            openchef_core::TaskStatus::Running,
            &format!("deferred request {id} approved; finishing it"),
        );
        self.inner.drive(&task);
        Ok(r.approval)
    }

    /// Requests, oldest first.
    ///
    /// # Errors
    ///
    /// When the store fails.
    pub async fn approvals(&self, f: ApprovalFilter) -> Result<Vec<Approval>, Error> {
        let mut list = self.inner.store.approvals(f).await?;
        {
            let state = self.inner.state();
            for a in &mut list {
                if let Some(h) = state.held.get(&a.id) {
                    a.held_until = Some(h.until);
                    a.answer.clone_from(&h.answer);
                }
            }
        }
        // Chef's own request names its conversation (D-089): its box opens wherever the
        // user is, since Chef waits for it.
        for a in &mut list {
            if let Some(c) = a.conversation
                && let Ok(row) = self.inner.store.conversation(c).await
            {
                let name = row.name.unwrap_or(row.title);
                a.about = Some(format!("{name} ({})", row.folder.display()));
            }
        }
        Ok(list)
    }

    /// Settles requests a previous daemon left pending: nobody waits for them.
    pub(super) async fn expire_stale(&self) -> Result<(), Error> {
        let _announcing = self.inner.announce.lock().await;
        for a in self.inner.store.expire_pending(RESTART_REASON).await? {
            self.inner.approval_event(EventKind::ApprovalDecided, &a);
        }
        Ok(())
    }
}

impl Inner {
    /// Tells the user a request waits, unless they watch its task. Chef's own request
    /// is always told: it has no task to watch.
    fn call_user(&self, a: &Approval) {
        if let Some(notify) = &self.notify
            && a.task_id.as_ref().is_none_or(|t| !self.events.watched(t))
        {
            notify("OpenChef needs you", &notification(a));
        }
    }

    /// A task's request goes to its event log; Chef's own request has none: its record
    /// is the request itself, on its conversation (D-089).
    fn approval_event(&self, kind: EventKind, a: &Approval) {
        let Some(task) = &a.task_id else {
            return;
        };
        let mut ev = Event::new(task, self.now(), kind);
        ev.agent = Some(a.agent.clone());
        ev.approval = Some(a.clone());
        self.sink.publish(ev);
    }
}

fn minutes(d: Duration) -> String {
    let m = d.as_secs() / 60;
    if m >= 1 {
        format!("{m} minutes")
    } else {
        format!("{} seconds", d.as_secs())
    }
}

/// The notification text, with the command that settles the request.
#[must_use]
pub(super) fn notification(a: &Approval) -> String {
    if a.kind == ApprovalKind::Question {
        return format!(
            "{} asks: {} (openchef answer {} \"…\")",
            a.agent, a.summary, a.id
        );
    }
    format!(
        "{} wants {}: {} (openchef approve {})",
        a.agent,
        a.tool.as_deref().unwrap_or("to act"),
        a.summary,
        a.id
    )
}
