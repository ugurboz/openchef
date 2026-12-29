//! The task API (§12.3) over the service, ported from Go `internal/daemon/tasks.go`:
//! run, list, get, cancel, retry, and watches that forward a task's live events to the
//! connection as notifications.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openchef_api::{
    CODE_APPROVAL_SETTLED, CODE_INVALID_PARAMS, CODE_TASK_INVALID, EditParams, FindingWire,
    ListParams, METHOD_PLAN_APPROVE, METHOD_PLAN_EDIT, METHOD_PLAN_GET, METHOD_PLAN_REJECT,
    METHOD_TASK_CANCEL, METHOD_TASK_GET, METHOD_TASK_LIST, METHOD_TASK_MERGE, METHOD_TASK_RETRY,
    METHOD_TASK_UNDO, METHOD_TASK_UNWATCH, METHOD_TASK_WATCH, METHOD_TEST_START, MergeResult,
    NOTIFY_EVENT, NOTIFY_WATCH_ENDED, PlanResult, RejectParams, StartParams, TaskDetail,
    TaskParams, TaskWire, UndoResult, WatchEnded, WatchParams, WatchResult, finished, rpc_error,
};
use openchef_core::{PermissionMode, TaskId};

use openchef_engine::plan::Plan;
use openchef_engine::service::{Error as ServiceError, Merged, RunRequest, Service, Subscription};
use openchef_runtime::linerpc::RpcError;
use openchef_store::TaskFilter;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{Conn, Method};

/// Bounds the events returned by one watch, so a replay fits one JSON-RPC message.
pub const MAX_REPLAY: usize = 5000;

/// One live watch: a connection following a task.
type WatchKey = (u64, TaskId);

/// The watches in progress. A small leaf value, never held across `.await` (D-030).
#[derive(Default)]
struct Watches {
    next: u64,
    /// Each watch's generation and the token that ends its forwarder.
    live: HashMap<WatchKey, (u64, CancellationToken)>,
}

struct Handlers {
    service: Service,
    watches: Mutex<Watches>,
    unmerged: Mutex<Unmerged>,
}

/// The tasks done lately whose change is not merged. Asking git takes several processes a
/// task and the TUI lists every second, so a look in the background serves a while.
#[derive(Default)]
struct Unmerged {
    looked: Option<tokio::time::Instant>,
    tasks: HashSet<TaskId>,
}

/// How long one look at git serves.
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(15);
/// The newest tasks one look goes through.
const LOOK_IN: u32 = 200;
/// The newest done tasks one look asks git about.
const LOOK_AT: usize = 10;

/// `test/start` over `service`, for end-to-end tests and their helper daemons: users
/// start work by telling Chef (D-080), so the real daemon does not register it.
#[must_use]
pub fn test_start_methods(service: Service) -> HashMap<String, Method> {
    let h = Arc::new(Handlers {
        service,
        watches: Mutex::new(Watches::default()),
        unmerged: Mutex::default(),
    });
    HashMap::from([(
        METHOD_TEST_START.to_owned(),
        method(&h, |h, _, p| async move { h.start(p).await }),
    )])
}

/// The task methods, served by `service`.
#[must_use]
pub fn task_methods(service: Service) -> HashMap<String, Method> {
    let h = Arc::new(Handlers {
        service,
        watches: Mutex::new(Watches::default()),
        unmerged: Mutex::default(),
    });
    let mut methods: HashMap<String, Method> = HashMap::new();
    methods.insert(
        METHOD_PLAN_GET.into(),
        method(&h, |h, _, p| async move { h.plan(p).await }),
    );
    methods.insert(
        METHOD_PLAN_APPROVE.into(),
        method(&h, |h, _, p| async move { h.approve(p).await }),
    );
    methods.insert(
        METHOD_PLAN_REJECT.into(),
        method(&h, |h, _, p| async move { h.reject(p).await }),
    );
    methods.insert(
        METHOD_PLAN_EDIT.into(),
        method(&h, |h, _, p| async move { h.edit(p).await }),
    );
    methods.insert(
        METHOD_TASK_LIST.into(),
        method(&h, |h, _, p| async move { h.list(p).await }),
    );
    methods.insert(
        METHOD_TASK_GET.into(),
        method(&h, |h, _, p| async move { h.get(p).await }),
    );
    methods.insert(
        METHOD_TASK_CANCEL.into(),
        method(&h, |h, _, p| async move { h.cancel(p).await }),
    );
    methods.insert(
        METHOD_TASK_RETRY.into(),
        method(&h, |h, _, p| async move { h.retry(p).await }),
    );
    methods.insert(
        METHOD_TASK_MERGE.into(),
        method(&h, |h, _, p| async move { h.merge(p).await }),
    );
    methods.insert(
        METHOD_TASK_UNDO.into(),
        method(&h, |h, _, p| async move { h.undo(p).await }),
    );
    methods.insert(
        openchef_api::METHOD_TASK_REPORT.into(),
        method(&h, |h, _, p| async move { h.report(p).await }),
    );
    methods.insert(
        openchef_api::METHOD_TASK_DIFF.into(),
        method(&h, |h, _, p| async move { h.diff(p).await }),
    );
    methods.insert(
        METHOD_TASK_WATCH.into(),
        method(&h, |h, c, p| async move { h.watch(c, p).await }),
    );
    methods.insert(
        METHOD_TASK_UNWATCH.into(),
        method(&h, |h, c, p| async move { h.unwatch(&c, p) }),
    );
    methods
}

/// Wraps a handler as a [`Method`].
fn method<F, Fut>(h: &Arc<Handlers>, f: F) -> Method
where
    F: Fn(Arc<Handlers>, Conn, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, RpcError>> + Send + 'static,
{
    let h = Arc::clone(h);
    let f = Arc::new(f);
    Arc::new(move |conn, params, _cancel| {
        let (h, f) = (Arc::clone(&h), Arc::clone(&f));
        Box::pin(async move { f(h, conn, params).await })
    })
}

pub(crate) fn decode<T: DeserializeOwned + Default>(params: Value) -> Result<T, RpcError> {
    if params.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(params)
        .map_err(|e| rpc_error(CODE_INVALID_PARAMS, format!("invalid params: {e}")))
}

pub(crate) fn decode_required<T: DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params)
        .map_err(|e| rpc_error(CODE_INVALID_PARAMS, format!("invalid params: {e}")))
}

pub(crate) fn encode(v: &impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::server(format!("encode result: {e}")))
}

pub(crate) fn task_id(s: &str) -> Result<TaskId, RpcError> {
    // The user typed it: what counts is that there is no such task, not the id's form.
    s.parse::<TaskId>()
        .map_err(|_malformed| rpc_error(CODE_TASK_INVALID, format!("no such task {s}")))
}

/// Turns service errors into JSON-RPC errors the CLI can show as they are.
pub(crate) fn rpc_err(e: &ServiceError) -> RpcError {
    match e {
        ServiceError::Invalid(message) => rpc_error(CODE_TASK_INVALID, message.clone()),
        ServiceError::Store(s) if s.is_not_found() => rpc_error(
            CODE_TASK_INVALID,
            s.to_string().replace("not found: ", "no such "),
        ),
        ServiceError::Settled { .. } => rpc_error(CODE_APPROVAL_SETTLED, e.to_string()),
        ServiceError::Store(_)
        | ServiceError::Engine(_)
        | ServiceError::EventLog(_)
        | ServiceError::StopTimeout
        | ServiceError::Withdrawn(_)
        | ServiceError::Stopping => RpcError::server(e.to_string()),
    }
}

impl Handlers {
    fn watches(&self) -> MutexGuard<'_, Watches> {
        self.watches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn start(&self, params: Value) -> Result<Value, RpcError> {
        let p: StartParams = decode_required(params)?;
        let (pipeline, yes) = (p.pipeline, p.yes);
        let req = request(p)?;
        let t = if pipeline {
            self.service.pipeline(req, yes).await
        } else {
            self.service.run(req).await
        }
        .map_err(|e| rpc_err(&e))?;
        encode(&TaskWire::from(&t))
    }

    async fn plan(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let d = self
            .service
            .get(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&plan_result(&d.task, &d.steps, &d.findings))
    }

    async fn approve(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let t = self
            .service
            .approve(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&TaskWire::from(&t))
    }

    async fn reject(&self, params: Value) -> Result<Value, RpcError> {
        let p: RejectParams = decode_required(params)?;
        let t = self
            .service
            .reject(&task_id(&p.id)?, p.reason.as_deref())
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&TaskWire::from(&t))
    }

    async fn edit(&self, params: Value) -> Result<Value, RpcError> {
        let p: EditParams = decode_required(params)?;
        let id = task_id(&p.id)?;
        let steps = self
            .service
            .edit_plan(&id, &p.plan)
            .await
            .map_err(|e| rpc_err(&e))?;
        let d = self.service.get(&id).await.map_err(|e| rpc_err(&e))?;
        encode(&plan_result(&d.task, &steps, &d.findings))
    }
}

/// A task with its plan; the title is the task's first line, since the plan's own
/// title is not stored.
fn plan_result(
    t: &openchef_core::Task,
    steps: &[openchef_core::Step],
    findings: &[openchef_store::FindingRow],
) -> PlanResult {
    PlanResult {
        task: TaskWire::from(t),
        plan: Plan::from_steps(&openchef_engine::service::title(&t.prompt), steps),
        findings: findings
            .iter()
            .filter(|f| f.phase == "council")
            .map(finding_wire)
            .collect(),
    }
}

/// An optional vocabulary value; empty is none, anything unknown is refused.
pub(crate) fn parse_opt<T>(v: Option<&str>) -> Result<Option<T>, RpcError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    v.filter(|v| !v.is_empty())
        .map(|v| {
            v.parse::<T>()
                .map_err(|e| rpc_error(CODE_TASK_INVALID, e.to_string()))
        })
        .transpose()
}

/// A run or pipeline request from its parameters.
fn request(p: StartParams) -> Result<RunRequest, RpcError> {
    let dir = PathBuf::from(&p.dir);
    if !dir.is_absolute() {
        return Err(rpc_error(
            CODE_INVALID_PARAMS,
            "dir must be an absolute path",
        ));
    }
    let permissions: Option<PermissionMode> = parse_opt(p.permission_mode.as_deref())?;
    let req = RunRequest {
        prompt: p.prompt,
        dir,
        verify: p.verify,
        agent: p.agent,
        // Only Chef chooses a model per task (D-092); the user pins one in `/model`.
        model: None,
        // Chef says what a task needs (D-096); a test start needs nothing.
        needs: Vec::new(),
        council: false,
        chef_pick: false,
        base_branch: None,
        importance: parse_opt(p.importance.as_deref())?,
        mode: parse_opt(p.mode.as_deref())?,
        permissions,
        sandbox: p.sandbox,
        unattended: p.unattended,
        // A task the user starts from the CLI or the TUI belongs to no conversation.
        conversation: None,
    };
    Ok(req)
}

impl Handlers {
    /// The unmerged tasks as last seen; starts a new look when that is old. The look lists
    /// the tasks itself: a caller may have asked for the active ones only.
    fn unmerged(self: &Arc<Self>) -> HashSet<TaskId> {
        let mut seen = self.unmerged.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.looked.is_none_or(|at| at.elapsed() >= LOOK_EVERY) {
            seen.looked = Some(tokio::time::Instant::now());
            let day_ago = time::OffsetDateTime::now_utc() - time::Duration::days(1);
            let h = Arc::clone(self);
            let _look = tokio::spawn(async move {
                let all = TaskFilter {
                    active: false,
                    limit: Some(LOOK_IN),
                };
                // What the last look saw stands until the store answers again.
                let Ok(tasks) = h.service.list(all).await else {
                    return;
                };
                let done = tasks.into_iter().filter(|t| {
                    t.status == openchef_core::TaskStatus::Done
                        && t.workspace == openchef_core::Workspace::Git
                        && t.branch.is_some()
                        && t.updated_at > day_ago
                });
                let mut left = HashSet::new();
                for t in done.take(LOOK_AT) {
                    if h.service.merged_into(&t).await.is_none() {
                        left.insert(t.id);
                    }
                }
                h.unmerged
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .tasks = left;
            });
        }
        seen.tasks.clone()
    }

    async fn list(self: &Arc<Self>, params: Value) -> Result<Value, RpcError> {
        let p: ListParams = decode(params)?;
        let tasks = self
            .service
            .list(TaskFilter {
                active: p.active,
                limit: p.limit,
            })
            .await
            .map_err(|e| rpc_err(&e))?;
        let unmerged = self.unmerged();
        let wire = |t: &openchef_core::Task| TaskWire {
            unmerged: unmerged.contains(&t.id),
            ..TaskWire::from(t)
        };
        encode(&tasks.iter().map(wire).collect::<Vec<_>>())
    }

    async fn get(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let d = self
            .service
            .get(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&TaskDetail {
            task: TaskWire::from(&d.task),
            steps: d.steps.iter().map(Into::into).collect(),
            attempts: d.attempts.iter().map(Into::into).collect(),
            findings: d.findings.iter().map(finding_wire).collect(),
            debate_turns: d.debate_turns.0,
            debate_budget: d.debate_turns.1,
            driving: d.driving,
            chef: d
                .chef
                .iter()
                .map(|c| openchef_api::ChefActionWire {
                    at: c
                        .at
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default(),
                    agent: c.agent.clone(),
                    tool: c.tool.clone(),
                    message: c.message.clone(),
                })
                .collect(),
        })
    }

    async fn report(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let r = self
            .service
            .report(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&r)
    }

    async fn diff(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let patch = self
            .service
            .diff(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&openchef_api::TaskDiff { task: p.id, patch })
    }

    async fn cancel(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let t = self
            .service
            .cancel(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&TaskWire::from(&t))
    }

    async fn undo(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let u = self
            .service
            .undo(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&UndoResult {
            task: TaskWire::from(&u.task),
            saved: u.saved,
            recover: u.recover,
        })
    }

    async fn retry(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let t = self
            .service
            .retry(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        encode(&TaskWire::from(&t))
    }

    async fn merge(&self, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let (t, merged) = self
            .service
            .merge(&task_id(&p.id)?)
            .await
            .map_err(|e| rpc_err(&e))?;
        let (outcome, commit, conflicts) = match merged {
            Some(Merged::FastForward(c)) => ("fast_forward", Some(c), Vec::new()),
            Some(Merged::Merge(c)) => ("merge", Some(c), Vec::new()),
            Some(Merged::Conflict(files)) => ("conflict", None, files),
            Some(Merged::Nothing) => ("nothing", None, Vec::new()),
            None => ("in_place", None, Vec::new()),
        };
        let hooks_skipped = if commit.is_some() {
            self.service.commit_hooks(&t).await
        } else {
            Vec::new()
        };
        encode(&MergeResult {
            task: TaskWire::from(&t),
            outcome: outcome.to_owned(),
            into: t.base_branch,
            commit,
            conflicts,
            hooks_skipped,
        })
    }

    /// Subscribes the connection to a task's events. Live events are forwarded as
    /// notifications by a task that ends with the subscription, an unwatch or the
    /// connection.
    async fn watch(self: Arc<Self>, conn: Conn, params: Value) -> Result<Value, RpcError> {
        let p: WatchParams = decode_required(params)?;
        let id = task_id(&p.id)?;
        let (mut past, sub) = self
            .service
            .watch(&id, p.replay)
            .await
            .map_err(|e| rpc_err(&e))?;
        let detail = match self.service.get(&id).await {
            Ok(d) => d,
            Err(e) => {
                self.service.unwatch(&sub);
                return Err(rpc_err(&e));
            }
        };
        let key: WatchKey = (conn.id(), id);
        let (generation, stop) = {
            let mut w = self.watches();
            w.next += 1;
            let generation = w.next;
            let stop = CancellationToken::new();
            if let Some((_, old)) = w.live.insert(key.clone(), (generation, stop.clone())) {
                old.cancel(); // a second watch of the same task replaces the first
            }
            (generation, stop)
        };
        let status = detail.task.status.to_string();
        // The newest events matter most.
        let omitted = past.len().saturating_sub(MAX_REPLAY);
        drop(past.drain(..omitted));
        let result = WatchResult {
            events: past,
            finished: finished(&status),
            status,
            omitted,
        };
        let handlers = Arc::clone(&self);
        drop(tokio::spawn(async move {
            handlers.forward(conn, key, generation, sub, stop).await;
        }));
        encode(&result)
    }

    async fn forward(
        &self,
        conn: Conn,
        key: WatchKey,
        generation: u64,
        mut sub: Subscription,
        stop: CancellationToken,
    ) {
        let closed = conn.closed();
        loop {
            let ev = tokio::select! {
                () = stop.cancelled() => break,
                () = closed.cancelled() => break,
                ev = sub.rx.recv() => ev,
            };
            let Some(ev) = ev else {
                if sub.lagged() {
                    self.ended(
                        &conn,
                        &key.1,
                        "the viewer fell behind; watch again to catch up",
                    )
                    .await;
                }
                break;
            };
            let Ok(params) = serde_json::to_value(&ev) else {
                break;
            };
            if conn.notify(NOTIFY_EVENT, params).await.is_err() {
                break; // the client is gone
            }
        }
        {
            let mut w = self.watches();
            if w.live.get(&key).is_some_and(|(g, _)| *g == generation) {
                drop(w.live.remove(&key));
            }
        }
        self.service.unwatch(&sub);
    }

    async fn ended(&self, conn: &Conn, id: &TaskId, reason: &str) {
        let ended = WatchEnded {
            id: id.to_string(),
            reason: reason.to_owned(),
        };
        if let Ok(params) = serde_json::to_value(&ended) {
            // Best effort: the client may be gone already.
            let _sent = conn.notify(NOTIFY_WATCH_ENDED, params).await;
        }
    }

    fn unwatch(&self, conn: &Conn, params: Value) -> Result<Value, RpcError> {
        let p: TaskParams = decode_required(params)?;
        let key: WatchKey = (conn.id(), task_id(&p.id)?);
        if let Some((_, stop)) = self.watches().live.remove(&key) {
            stop.cancel();
        }
        Ok(Value::Object(serde_json::Map::new()))
    }
}

fn finding_wire(f: &openchef_store::FindingRow) -> FindingWire {
    FindingWire {
        step: f.step_index,
        phase_name: f.phase.clone(),
        attempt: f.attempt_id,
        round: f.round,
        id: f.finding.clone(),
        severity: f.severity.clone(),
        file: f.file.clone(),
        line: f.line,
        contract: f.contract.clone(),
        claim: f.claim.clone(),
        evidence: f.evidence.clone(),
        fix: f.fix.clone(),
        status: f.status.clone(),
        note: f.note.clone(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use openchef_engine::service::RunRequest;
    use openchef_fake::Turn;
    use serde_json::json;

    use super::{Handlers, Unmerged, Watches};

    /// Whoever lists only the active tasks (`openchef status`, an update) does not take
    /// the "not merged" mark from the finished ones.
    #[tokio::test(flavor = "multi_thread")]
    async fn listing_active_tasks_keeps_the_not_merged_mark() {
        let dir = tempfile::tempdir().unwrap();
        let (s, fake) = crate::chef::tests::service(dir.path()).await;
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "t"],
            &["config", "user.email", "t@t"],
            &["commit", "-q", "--allow-empty", "-m", "i"],
        ] {
            let ok = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap();
            assert!(ok.success(), "git {args:?}");
        }
        fake.push([Turn::completed("done")]);
        let task = s
            .run(RunRequest {
                prompt: "do it".into(),
                dir: repo,
                ..RunRequest::default()
            })
            .await
            .unwrap();
        let h = Arc::new(Handlers {
            service: s.clone(),
            watches: Mutex::new(Watches::default()),
            unmerged: Mutex::new(Unmerged::default()),
        });
        let marked = async || {
            let all = h.list(json!({})).await.unwrap();
            all[0]["unmerged"] == json!(true)
        };
        for _ in 0..500 {
            if s.get(&task.id).await.unwrap().task.status == openchef_core::TaskStatus::Done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A look that ends replaces what the last one saw, this task too.
        let before: openchef_core::TaskId = "bbbbbbbbb2".parse().unwrap();
        for active in [false, true] {
            {
                let mut seen = h.unmerged.lock().unwrap();
                seen.looked = None;
                seen.tasks.insert(before.clone());
            }
            let _listed = h.list(json!({ "active": active })).await.unwrap();
            for _ in 0..3000 {
                if !h.unmerged.lock().unwrap().tasks.contains(&before) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(marked().await, "after a list with active: {active}");
        }
    }
}
