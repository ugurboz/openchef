//! The approval queue API (§9.2), ported from Go `internal/daemon/approvals.go`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openchef_api::{
    ApprovalListParams, ApprovalWatchParams, ApproveDeferredParams, AskParams, AskResult,
    CODE_INVALID_PARAMS, CODE_TASK_INVALID, DecideParams, METHOD_APPROVAL_APPROVE_DEFERRED,
    METHOD_APPROVAL_ASK, METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_APPROVAL_REJECT,
    METHOD_APPROVAL_WATCH, RejectDeferredParams, Remember, Verdict, rpc_error,
};
use openchef_core::{
    ApprovalKind, ApprovalStatus, AttemptStatus, Backend, DecidedBy, Decision, Task,
};
use openchef_engine::service::{AskRequest, Error as ServiceError, OverruleWindow, Service};
use openchef_runtime::linerpc::RpcError;
use openchef_store::ApprovalFilter;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::Method;
use crate::approver::{AWAY, LateQueue, ask_until_away, log_unrecorded};
use crate::away::Away;
use crate::server::Conn;
use crate::tasks::{decode, decode_required, encode, rpc_err, task_id};

/// The approval methods, served by `service`. Without the user's settings file
/// "never ask again" is refused (D-056).
#[must_use]
pub fn approval_methods(service: Service) -> HashMap<String, Method> {
    approval_methods_with(service, None, Attached::default(), None, Arc::default())
}

/// The folders whose requests a connected client shows the user, by connection
/// (D-068). A small leaf value, never held across `.await` (D-030).
#[derive(Debug, Clone, Default)]
pub(crate) struct Attached(Arc<Mutex<HashMap<u64, PathBuf>>>);

impl Attached {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, PathBuf>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn attach(&self, conn: u64, folder: PathBuf) {
        drop(self.lock().insert(conn, folder));
    }

    fn detach(&self, conn: u64) {
        drop(self.lock().remove(&conn));
    }

    /// Whether a client shows `folder`'s requests now.
    fn shows(&self, folder: &Path) -> bool {
        self.lock().values().any(|f| f == folder)
    }
}

/// How long the user may stop what Chef allows on a task (D-068): `seconds()` on the
/// host while a client shows its folder, read per request so `config/reload` applies it
/// (#148). A sandboxed task's decisions are final, and an unattended task, or one while
/// the user is `away`, has nobody to hold them for.
pub(crate) fn overrule_window(
    attached: Attached,
    away: Arc<Away>,
    seconds: impl Fn() -> u32 + Send + Sync + 'static,
) -> OverruleWindow {
    Arc::new(move |t: &Task| {
        let seconds = seconds();
        let held = seconds > 0
            && t.backend != Backend::Sandbox
            && !t.unattended
            && !away.is_on()
            && attached.shows(&t.repo_root);
        if held {
            Duration::from_secs(seconds.into())
        } else {
            Duration::ZERO
        }
    })
}

/// The approval methods; `settings` is the user's settings file that "never ask
/// again" writes to (D-056); `switch` is their away switch, which questions obey too;
/// Chef answers a question first while `chef` says it can work (D-105).
#[must_use]
pub(crate) fn approval_methods_with(
    service: Service,
    settings: Option<PathBuf>,
    attached: Attached,
    switch: Option<Arc<Away>>,
    chef: Arc<AtomicBool>,
) -> HashMap<String, Method> {
    let service = Arc::new(service);
    let settings = Arc::new(settings);
    let mut methods: HashMap<String, Method> = HashMap::new();
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_LIST.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { list(&s, params).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_DECIDE.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            let settings = Arc::clone(&settings);
            Box::pin(async move { decide(&s, params, settings.as_deref()).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_REJECT.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { reject(&s, params).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_APPROVE_DEFERRED.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { approve_deferred(&s, params).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_WATCH.into(),
        Arc::new(move |conn, params, _cancel| {
            let (s, attached) = (Arc::clone(&s), attached.clone());
            Box::pin(async move { watch(&s, &attached, conn, params).await })
        }),
    );
    let s = service;
    methods.insert(
        METHOD_APPROVAL_ASK.into(),
        Arc::new(move |_conn, params, cancel| {
            let (s, switch) = (Arc::clone(&s), switch.clone());
            let chef = chef.load(Ordering::Relaxed);
            Box::pin(async move { ask(&s, params, cancel, switch.as_deref(), chef).await })
        }),
    );
    methods
}

async fn list(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: ApprovalListParams = decode(params)?;
    let filter = ApprovalFilter {
        task: p.task.as_deref().map(task_id).transpose()?,
        // Deferred ones are settled for the agent, so they need `all` off on their own.
        pending: !p.all && !p.deferred,
        deferred: p.deferred,
        limit: p.limit,
    };
    encode(&s.approvals(filter).await.map_err(|e| rpc_err(&e))?)
}

/// `approval/watch`: the connection shows the folder of `dir` until it closes.
async fn watch(
    s: &Service,
    attached: &Attached,
    conn: Conn,
    params: Value,
) -> Result<Value, RpcError> {
    let p: ApprovalWatchParams = decode_required(params)?;
    let folder = s
        .project_of(Path::new(&p.dir))
        .await
        .map_err(|e| rpc_err(&e))?;
    let id = conn.id();
    attached.attach(id, folder);
    let (attached, closed) = (attached.clone(), conn.closed());
    drop(tokio::spawn(async move {
        closed.cancelled().await;
        attached.detach(id);
    }));
    Ok(Value::Object(serde_json::Map::new()))
}

async fn reject(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: RejectDeferredParams = decode_required(params)?;
    let reason = p.reason.filter(|r| !r.trim().is_empty());
    match s.reject_deferred(p.id, reason).await {
        Ok(a) => encode(&a),
        Err(ServiceError::Store(e)) if e.is_not_found() => Err(rpc_error(
            CODE_TASK_INVALID,
            format!("no such request {}", p.id),
        )),
        Err(e) => Err(rpc_err(&e)),
    }
}

/// Why a deferred request is the user's to run (#575): a command that runs as another
/// user. Resumed, the agent would run it in the sandbox, where it cannot work, and it
/// needs the user's password.
fn run_it_yourself(a: &openchef_core::Approval) -> Option<String> {
    a.tool.as_ref()?;
    let cmd = openchef_permissions::risk::as_another_user(&a.summary)?;
    Some(format!(
        "OpenChef cannot run `{cmd}` for an agent: it runs as another user, which the \
         sandbox forbids and which needs your password. Run it yourself in a terminal, then \
         reject request {} to close it",
        a.id
    ))
}

async fn approve_deferred(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: ApproveDeferredParams = decode_required(params)?;
    // #575: resumed, the agent would run it in the sandbox, where it cannot work.
    if let Ok(a) = s.approval(p.id).await
        && let Some(why) = run_it_yourself(&a)
    {
        return Err(rpc_error(CODE_TASK_INVALID, why));
    }
    match s.approve_deferred(p.id).await {
        Ok(a) => encode(&a),
        Err(ServiceError::Store(e)) if e.is_not_found() => Err(rpc_error(
            CODE_TASK_INVALID,
            format!("no such request {}", p.id),
        )),
        Err(e) => Err(rpc_err(&e)),
    }
}

async fn decide(s: &Service, params: Value, settings: Option<&Path>) -> Result<Value, RpcError> {
    let p: DecideParams = decode_required(params)?;
    if let Some(what) = p.remember {
        if p.verdict != Verdict::Allow {
            return Err(rpc_error(
                CODE_INVALID_PARAMS,
                "only an allowed request can be remembered",
            ));
        }
        // Remembered before the request is settled: when the rule cannot be written,
        // nothing is decided and the user can still answer plainly.
        remember(s, p.id, what, settings).await?;
    }
    let status = match p.verdict {
        Verdict::Allow => ApprovalStatus::Allowed,
        Verdict::Deny => ApprovalStatus::Denied,
        Verdict::Answer => ApprovalStatus::Answered,
    };
    let text = p.text.filter(|t| !t.is_empty());
    match s.decide(p.id, status, text).await {
        Ok(a) => encode(&a),
        // Users settle "requests" (`openchef approve 12`), whatever the store calls them.
        Err(ServiceError::Store(e)) if e.is_not_found() => Err(rpc_error(
            CODE_TASK_INVALID,
            format!("no such request {}", p.id),
        )),
        Err(e) => Err(rpc_err(&e)),
    }
}

/// Writes what "don't ask again" means for request `id` (D-056): its rules into the
/// project's local settings, or every tool into the user's settings.
async fn remember(
    s: &Service,
    id: i64,
    what: Remember,
    settings: Option<&Path>,
) -> Result<(), RpcError> {
    let invalid = |m: String| rpc_error(CODE_TASK_INVALID, m);
    let a = match s.approval(id).await {
        Ok(a) => a,
        Err(ServiceError::Store(e)) if e.is_not_found() => {
            return Err(invalid(format!("no such request {id}")));
        }
        Err(e) => return Err(rpc_err(&e)),
    };
    // The rule outlives the request: one already settled (expired, withdrawn, decided)
    // must not leave a permanent rule behind its "settled" error.
    if a.status != ApprovalStatus::Pending {
        return Err(invalid(format!("request {id} is already {}", a.status)));
    }
    if a.kind == ApprovalKind::Question || a.kind == ApprovalKind::ModeChange {
        return Err(invalid(format!(
            "request {id} is a {}, which is never remembered",
            a.kind
        )));
    }
    let written = match what {
        Remember::Project => {
            if a.options.is_empty() {
                return Err(invalid(format!(
                    "request {id} has nothing to remember: it runs commands only known at run time"
                )));
            }
            // A task's rules go to its repository; Chef's own to its conversation's
            // project (D-089).
            let root = match (&a.task_id, a.conversation) {
                (Some(t), _) => s.get(t).await.map_err(|e| rpc_err(&e))?.task.repo_root,
                (None, Some(c)) => {
                    s.conversation(c, 0)
                        .await
                        .map_err(|e| rpc_err(&e))?
                        .0
                        .folder
                }
                (None, None) => return Err(invalid(format!("request {id} has no project"))),
            };
            let file = root.join(openchef_permissions::LOCAL_SETTINGS);
            openchef_permissions::remember::allow(&file, &a.options).map(|()| ignore_locally(&root))
        }
        Remember::Everything => {
            let Some(file) = settings else {
                return Err(invalid("this daemon has no user settings file".into()));
            };
            let rules: Vec<String> = openchef_permissions::remember::EVERYTHING
                .iter()
                .map(|r| (*r).to_owned())
                .collect();
            openchef_permissions::remember::allow(file, &rules)
        }
    };
    written.map_err(|e| invalid(format!("could not remember request {id}: {e}")))
}

/// Keeps the project's personal settings file out of `git status`, as Claude Code
/// does for its own: a line in `.git/info/exclude` of a repository's main checkout.
/// Best effort: a repository without one, or a worktree, only shows the file.
fn ignore_locally(repo_root: &Path) {
    let exclude = repo_root.join(".git").join("info").join("exclude");
    if !repo_root.join(".git").is_dir() {
        return;
    }
    let line = format!("/{}", openchef_permissions::LOCAL_SETTINGS);
    let text = std::fs::read_to_string(&exclude).unwrap_or_default();
    if text.lines().any(|l| l.trim() == line) {
        return;
    }
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let wrote = std::fs::create_dir_all(exclude.parent().unwrap_or(repo_root))
        .and_then(|()| std::fs::write(&exclude, format!("{text}{sep}{line}\n")));
    if let Err(e) = wrote {
        use std::io::Write as _;
        // The daemon log is best effort.
        let _logged = writeln!(
            std::io::stderr(),
            "permissions: could not add {line} to {}: {e}",
            exclude.display()
        );
    }
}

/// Whether the user is away for this question: their switch is on (D-079), or the task is
/// unattended (D-044) and the asking agent's running attempt works after plan approval.
/// The decision rests on the daemon's own records, not on anything the asking process says.
async fn away(s: &Service, req: &AskRequest, switch: Option<&Away>) -> Result<bool, ServiceError> {
    if switch.is_some_and(Away::is_on) {
        return Ok(true);
    }
    let Some(task) = &req.task else {
        return Ok(false);
    };
    let detail = s.get(task).await?;
    if !detail.task.unattended {
        return Ok(false);
    }
    Ok(detail
        .attempts
        .iter()
        .rev()
        .find(|a| a.agent == req.agent && a.status == AttemptStatus::Running)
        .is_some_and(|a| crate::approver::after_plan(a.role)))
}

/// Answers at once with the away answer and records it; a failed record never blocks
/// the agent, as for questions asked through the runtime ([`crate::approver`]).
async fn answer_away(s: &Service, req: AskRequest) -> Result<Value, RpcError> {
    let recorded = s
        .record(
            req,
            Decision {
                status: ApprovalStatus::Answered,
                answer: Some(AWAY.to_owned()),
                decided_by: DecidedBy::Unattended,
            },
        )
        .await;
    if let Err(e) = recorded {
        log_unrecorded(&e);
    }
    encode(&AskResult {
        status: ApprovalStatus::Answered.to_string(),
        answer: Some(AWAY.to_owned()),
    })
}

/// Waits for the answer; the client going away withdraws the question.
async fn ask(
    s: &Service,
    params: Value,
    cancel: CancellationToken,
    switch: Option<&Away>,
    chef: bool,
) -> Result<Value, RpcError> {
    let p: AskParams = decode_required(params)?;
    if p.agent.is_empty() || p.question.is_empty() {
        return Err(rpc_error(
            CODE_INVALID_PARAMS,
            "agent and question are required",
        ));
    }
    let req = AskRequest {
        task: Some(task_id(&p.task)?),
        conversation: None,
        agent: p.agent,
        kind: ApprovalKind::Question,
        tool: None,
        summary: p.question,
        options: p.options,
        raw: None,
        chef,
        undecided: None,
    };
    if away(s, &req, switch).await.map_err(|e| rpc_err(&e))? {
        return answer_away(s, req).await;
    }
    let queue = LateQueue::default();
    queue.set(s.clone());
    let Some(asked) = ask_until_away(&queue, req.clone(), &cancel, switch).await else {
        return answer_away(s, req).await;
    };
    let a = asked.map_err(|e| rpc_err(&e))?;
    let answered = a.status == ApprovalStatus::Answered;
    encode(&AskResult {
        status: a.status.to_string(),
        answer: a.answer.filter(|_| answered),
    })
}

/// The whole service API: tasks and approvals.
#[must_use]
pub fn service_methods(service: Service) -> HashMap<String, Method> {
    let mut methods = crate::task_methods(service.clone());
    methods.extend(approval_methods(service));
    methods
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::time::Duration;

    use openchef_core::{Approval, ApprovalKind, ApprovalStatus, Task};
    use openchef_engine::service::{AskRequest, RunRequest, Service};
    use openchef_fake::Turn;
    use openchef_store::ApprovalFilter;
    use serde_json::json;
    use tokio_util::sync::CancellationToken;

    use openchef_core::DecidedBy;
    use openchef_engine::service::OVERRULED;

    use super::{Attached, decide, ignore_locally, overrule_window, run_it_yourself};
    use crate::away::{Away, AwayState};

    /// A running folder task on a fake agent that never finishes its turn.
    async fn running(dir: &std::path::Path) -> (Service, Task) {
        let (s, fake) = crate::chef::tests::service(dir).await;
        let folder = dir.join("work");
        std::fs::create_dir_all(&folder).unwrap();
        fake.push([Turn {
            hang: true,
            ..Turn::default()
        }]);
        let task = s
            .run(RunRequest {
                prompt: "do it".into(),
                dir: folder,
                ..RunRequest::default()
            })
            .await
            .unwrap();
        (s, task)
    }

    /// Raises a command request with the rules "don't ask again" would add.
    async fn ask(
        s: &Service,
        task: &Task,
        options: &[&str],
    ) -> (i64, tokio::task::JoinHandle<Approval>) {
        ask_as(s, task, options, false).await
    }

    /// [`ask`], routed to Chef first when `chef` (D-046).
    async fn ask_as(
        s: &Service,
        task: &Task,
        options: &[&str],
        chef: bool,
    ) -> (i64, tokio::task::JoinHandle<Approval>) {
        let req = AskRequest {
            task: Some(task.id.clone()),
            conversation: None,
            agent: "opus".into(),
            kind: ApprovalKind::Command,
            tool: Some("Bash".into()),
            summary: "npm test".into(),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            raw: None,
            chef,
            undecided: None,
        };
        let service = s.clone();
        let asked =
            tokio::spawn(async move { service.ask(req, &CancellationToken::new()).await.unwrap() });
        let pending = ApprovalFilter {
            pending: true,
            ..ApprovalFilter::default()
        };
        for _ in 0..500 {
            if let Some(a) = s.approvals(pending.clone()).await.unwrap().last()
                && a.status == ApprovalStatus::Pending
                && a.held_until.is_none()
            {
                return (a.id, asked);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending request");
    }

    /// D-105: a question a CLI asks with `openchef ask` goes to Chef first, as one asked
    /// through the runtime does, while Chef can work.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_clis_question_goes_to_chef_first_while_it_can_work() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        for chef in [true, false] {
            let params = json!({"task": task.id, "agent": "opus", "question": "Tabs?"});
            let service = s.clone();
            let asked = tokio::spawn(async move {
                super::ask(&service, params, CancellationToken::new(), None, chef).await
            });
            let pending = ApprovalFilter {
                pending: true,
                ..ApprovalFilter::default()
            };
            let mut waiting = Vec::new();
            for _ in 0..500 {
                waiting = s.approvals(pending.clone()).await.unwrap();
                if !waiting.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(waiting[0].chef, chef, "Chef can work: {chef}");
            s.decide(waiting[0].id, ApprovalStatus::Answered, Some("tabs".into()))
                .await
                .unwrap();
            assert_eq!(asked.await.unwrap().unwrap()["answer"], "tabs");
        }
    }

    fn allow_rules(file: &std::path::Path) -> Vec<String> {
        let policy = openchef_permissions::load(Some(file), None).unwrap();
        policy.allow.into_iter().map(|r| r.raw).collect()
    }

    #[tokio::test]
    async fn remembering_for_the_project_writes_its_local_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        let (id, asked) = ask(&s, &task, &["Bash(npm test:*)"]).await;
        let params = json!({"id": id, "verdict": "allow", "remember": "project"});
        decide(&s, params, None).await.unwrap();
        assert_eq!(asked.await.unwrap().status, ApprovalStatus::Allowed);
        let file = task.repo_root.join(openchef_permissions::LOCAL_SETTINGS);
        assert_eq!(allow_rules(&file), ["Bash(npm test:*)"]);
    }

    #[tokio::test]
    async fn remembering_everything_writes_the_user_settings() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        let settings = dir.path().join("settings.toml");
        let (id, asked) = ask(&s, &task, &["Bash(npm test:*)"]).await;
        let params = json!({"id": id, "verdict": "allow", "remember": "everything"});
        decide(&s, params, Some(&settings)).await.unwrap();
        assert_eq!(asked.await.unwrap().status, ApprovalStatus::Allowed);
        assert_eq!(
            allow_rules(&settings),
            openchef_permissions::remember::EVERYTHING
        );
    }

    #[tokio::test]
    async fn nothing_is_decided_when_nothing_can_be_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        let (id, asked) = ask(&s, &task, &[]).await;
        for params in [
            json!({"id": id, "verdict": "allow", "remember": "project"}),
            json!({"id": id, "verdict": "deny", "remember": "project"}),
            json!({"id": id, "verdict": "allow", "remember": "everything"}),
        ] {
            assert!(decide(&s, params.clone(), None).await.is_err(), "{params}");
        }
        assert_eq!(
            s.approval(id).await.unwrap().status,
            ApprovalStatus::Pending
        );
        decide(&s, json!({"id": id, "verdict": "deny"}), None)
            .await
            .unwrap();
        assert_eq!(asked.await.unwrap().status, ApprovalStatus::Denied);
    }

    /// D-068: Chef's "allow" is held only on the host, only while a client shows the
    /// task's folder, only for an attended task, and not with the window at `0`.
    #[tokio::test]
    async fn a_hold_needs_a_watching_client_on_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let (_s, task) = running(dir.path()).await;
        let attached = Attached::default();
        let seconds = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(2));
        let away = std::sync::Arc::new(Away::in_memory(AwayState::default()));
        let window = overrule_window(attached.clone(), std::sync::Arc::clone(&away), {
            let seconds = std::sync::Arc::clone(&seconds);
            move || seconds.load(std::sync::atomic::Ordering::Relaxed)
        });
        assert_eq!(window(&task), Duration::ZERO, "no client shows the folder");
        attached.attach(7, dir.path().join("elsewhere"));
        assert_eq!(window(&task), Duration::ZERO, "a client of another folder");
        attached.attach(8, task.repo_root.clone());
        assert_eq!(window(&task), Duration::from_secs(2), "a client shows it");
        seconds.store(4, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            window(&task),
            Duration::from_secs(4),
            "a reloaded window applies to the next request (#148)"
        );
        let sandboxed = Task {
            backend: openchef_core::Backend::Sandbox,
            ..task.clone()
        };
        assert_eq!(window(&sandboxed), Duration::ZERO, "a sandboxed task");
        let unattended = Task {
            unattended: true,
            ..task.clone()
        };
        assert_eq!(window(&unattended), Duration::ZERO, "an unattended task");
        for (on, want) in [(true, 0), (false, 4)] {
            away.set(AwayState { on, sandbox: true }).unwrap();
            assert_eq!(window(&task), Duration::from_secs(want), "away: {on}");
        }
        assert_eq!(
            overrule_window(attached.clone(), away, || 0)(&task),
            Duration::ZERO,
            "the window is off"
        );
        attached.detach(8);
        assert_eq!(window(&task), Duration::ZERO, "the client left");
    }

    /// Holds Chef's "allow" on every task for `seconds`, as a watching TUI does.
    fn hold_for(s: &Service, seconds: u64) {
        s.set_overrule_window(std::sync::Arc::new(move |_| Duration::from_secs(seconds)));
    }

    /// D-068: what Chef allows waits for the window, shown to the user with Chef's
    /// reason, then runs as Chef decided.
    #[tokio::test]
    async fn chef_allowed_runs_after_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        hold_for(&s, 2);
        let (id, asked) = ask_as(&s, &task, &[], true).await;
        let start = std::time::Instant::now();
        let held = s
            .decide_as(
                id,
                ApprovalStatus::Allowed,
                Some("Chef: routine".into()),
                DecidedBy::Chef,
            )
            .await
            .unwrap();
        assert!(held.held_until.is_some(), "{held:?}");
        let pending = ApprovalFilter {
            pending: true,
            ..ApprovalFilter::default()
        };
        let shown = s.approvals(pending).await.unwrap();
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert_eq!(shown[0].answer.as_deref(), Some("Chef: routine"));
        assert!(shown[0].held_until.is_some());
        let again = s
            .decide_as(
                id,
                ApprovalStatus::Denied,
                Some("no".into()),
                DecidedBy::Chef,
            )
            .await;
        assert!(again.is_err(), "Chef's decision is made: {again:?}");
        let got = asked.await.unwrap();
        assert!(
            start.elapsed() >= Duration::from_secs(2),
            "held for the window"
        );
        assert_eq!(
            (got.status, got.decided_by, got.answer.as_deref()),
            (
                ApprovalStatus::Allowed,
                Some(DecidedBy::Chef),
                Some("Chef: routine")
            )
        );
    }

    /// D-068: "Stop" within the window denies the request for the user and records
    /// Chef's action as overruled; "Let it run" runs it at once as Chef decided; a
    /// denial by Chef is never held.
    #[tokio::test]
    async fn the_user_stops_or_lets_run_what_chef_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        hold_for(&s, 600);
        let (stop, stopped) = ask_as(&s, &task, &[], true).await;
        let allow = |id| {
            s.decide_as(
                id,
                ApprovalStatus::Allowed,
                Some("Chef: routine".into()),
                DecidedBy::Chef,
            )
        };
        allow(stop).await.unwrap();
        decide(&s, json!({"id": stop, "verdict": "deny"}), None)
            .await
            .unwrap();
        let got = stopped.await.unwrap();
        assert_eq!(
            (got.status, got.decided_by, got.answer.as_deref()),
            (
                ApprovalStatus::Denied,
                Some(DecidedBy::User),
                Some(OVERRULED)
            )
        );
        let actions: Vec<String> = s
            .get(&task.id)
            .await
            .unwrap()
            .chef
            .iter()
            .map(|c| format!("{}: {}", c.tool, c.message))
            .collect();
        assert_eq!(
            actions,
            [format!(
                "approve: request {stop}: routine; overruled by the user"
            )]
        );

        let (run, ran) = ask_as(&s, &task, &[], true).await;
        allow(run).await.unwrap();
        decide(&s, json!({"id": run, "verdict": "allow"}), None)
            .await
            .unwrap();
        let got = ran.await.unwrap();
        assert_eq!(
            (got.status, got.decided_by),
            (ApprovalStatus::Allowed, Some(DecidedBy::Chef))
        );

        let (deny, denied) = ask_as(&s, &task, &[], true).await;
        let refused = s
            .decide_as(deny, ApprovalStatus::Denied, None, DecidedBy::Chef)
            .await
            .unwrap();
        assert_eq!(refused.held_until, None, "a denial is never held");
        assert_eq!(denied.await.unwrap().status, ApprovalStatus::Denied);
    }

    #[tokio::test]
    async fn a_settled_request_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let (s, task) = running(dir.path()).await;
        let settings = dir.path().join("settings.toml");
        let (id, asked) = ask(&s, &task, &["Bash(npm test:*)"]).await;
        decide(&s, json!({"id": id, "verdict": "deny"}), None)
            .await
            .unwrap();
        assert_eq!(asked.await.unwrap().status, ApprovalStatus::Denied);
        for params in [
            json!({"id": id, "verdict": "allow", "remember": "project"}),
            json!({"id": id, "verdict": "allow", "remember": "everything"}),
        ] {
            assert!(
                decide(&s, params.clone(), Some(&settings)).await.is_err(),
                "{params}"
            );
        }
        let file = task.repo_root.join(openchef_permissions::LOCAL_SETTINGS);
        assert!(!file.exists(), "a project rule was written");
        assert!(!settings.exists(), "a user rule was written");
    }

    #[test]
    fn the_local_settings_file_stays_out_of_git_status() {
        let repo = tempfile::tempdir().unwrap();
        ignore_locally(repo.path());
        assert!(
            !repo.path().join(".git").exists(),
            "not a repository: untouched"
        );
        std::fs::create_dir_all(repo.path().join(".git/info")).unwrap();
        std::fs::write(repo.path().join(".git/info/exclude"), "# git's own\n*.log").unwrap();
        ignore_locally(repo.path());
        ignore_locally(repo.path());
        let text = std::fs::read_to_string(repo.path().join(".git/info/exclude")).unwrap();
        assert_eq!(text, "# git's own\n*.log\n/.openchef/settings.local.toml\n");
    }

    /// #575: a deferred `sudo` is the user's to run; other commands resume the agent.
    #[test]
    fn a_deferred_command_as_another_user_is_the_users_to_run() {
        let now = time::OffsetDateTime::now_utc();
        let request = |tool: Option<&str>, summary: &str| Approval {
            id: 7,
            task_id: None,
            conversation: None,
            agent: "opus".into(),
            kind: ApprovalKind::Command,
            status: ApprovalStatus::Deferred,
            tool: tool.map(str::to_owned),
            summary: summary.into(),
            options: Vec::new(),
            answer: None,
            decided_by: None,
            chef: false,
            resumed: false,
            created_at: now,
            expires_at: now,
            decided_at: None,
            held_until: None,
            about: None,
            runs: None,
            purpose: None,
        };
        let why = run_it_yourself(&request(Some("Bash"), "cd /tmp && sudo -n true")).unwrap();
        assert!(
            why.contains("`sudo -n true`") && why.contains("reject request 7"),
            "{why}"
        );
        for (tool, summary) in [
            (Some("Bash"), "npm install"),
            (Some("Bash"), "echo sudo"),
            (None, "sudo make install"),
        ] {
            assert_eq!(run_it_yourself(&request(tool, summary)), None, "{summary}");
        }
    }
}
