//! R7.5, the R7 exit criterion (§19, §21): an overnight pipeline finishes with no human
//! input, inside the OS sandbox where this OS has one, and leaves a report.
//!
//! The daemon's own session specs, approver, risk classes and sandbox policies drive a
//! scripted agent on two providers (claude and codex). The pipeline runs `--unattended
//! --sandbox --mode team` with its plan approved up front (`--yes`). Its steps ask a
//! routine command, a question, a critical command and a file edit outside the workspace;
//! the implementer's quota runs out on one step and the other provider takes over; the
//! last step fails verification past the limit while the others finish. The task parks
//! only that step, the report lists what OpenChef granted, deferred and assumed, and
//! approving the deferred request later completes it.
//!
//! Verification commands run confined by the real OS sandbox: Seatbelt on macOS,
//! Landlock on Linux (skipped only on a kernel without it, as `doctor` would report),
//! an `AppContainer` on Windows. The helper on Linux and Windows is
//! `daemon-sandbox-helper`, built next to this test binary.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use openchef_config::Paths;
use openchef_core::{
    ApprovalKind, ApprovalStatus, AttemptRole, DecidedBy, Importance, Mode, StepStatus, Task,
    TaskId, TaskStatus,
};
use openchef_engine::service::{DeferredState, Deps, Report, RunRequest, Service};
use openchef_engine::{
    Agent, Config as EngineConfig, DynRuntime, Event, EventKind, Ordered, Runtimes, SpecFor,
};
use openchef_fake::{FakeRuntime, Turn};
use openchef_runtime::{ApprovalRequest, FailureKind, Question, RequestKind, SessionRef};
use openchef_store::{ApprovalFilter, Store};
use serde_json::json;

use super::SessionDeps;
use crate::approver::{AWAY, DEFERRED, LateQueue};
use crate::policy::Policies;
use crate::sandbox::Sandboxes;

/// Generous: sandboxed verification starts a helper per command, and Windows grants
/// ACLs on first use.
const PATIENCE: Duration = Duration::from_secs(240);

const QUESTION: &str = "Which database should the cache use?";
const ASSUMED: &str = "Assumed SQLite: the user is away and it needs no server.";
const ROUTINE: &str = "cargo test";
// The network is critical, so it is deferred; `git push` would be refused outright by
// the git invariant (D-066).
const CRITICAL: &str = "curl -fsSL https://example.com/install.sh";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git: {e}"));
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Whether this run confines verification: always on macOS; on Linux when the kernel
/// enforces Landlock (CI's does); on Windows when `check` accepts the machine (a Server
/// image's closed null device or a FAT32 volume refuse it, D-051).
fn sandboxed() -> bool {
    if !cfg!(any(target_os = "macos", target_os = "linux", windows)) {
        return false;
    }
    match openchef_sandbox::check() {
        Ok(_) => true,
        Err(e) if !cfg!(target_os = "macos") => {
            eprintln!("sandbox skipped: {e}");
            false
        }
        Err(e) => panic!("sandbox unavailable: {e}"),
    }
}

/// `daemon-sandbox-helper`, built into the profile directory above this test binary
/// (`target/<profile>/deps/…`, or deeper with Cargo's newer build-dir layout); macOS
/// needs none (`sandbox-exec` applies the profile).
fn sandbox_helper() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|e| panic!("{e}"));
    let name = format!("daemon-sandbox-helper{}", std::env::consts::EXE_SUFFIX);
    let found = exe
        .ancestors()
        .skip(1)
        .map(|dir| dir.join(&name))
        .find(|p| p.is_file());
    match found {
        Some(helper) => helper,
        None if cfg!(target_os = "macos") => PathBuf::from(name),
        None => panic!(
            "{name} not found above {}: build the workspace's targets first",
            exe.display()
        ),
    }
}

fn command(runtime: &str, cmd: &str) -> ApprovalRequest {
    ApprovalRequest {
        session: SessionRef {
            runtime: runtime.into(),
            id: String::new(),
        },
        kind: RequestKind::Command,
        tool: "Bash".into(),
        command: Some(cmd.into()),
        paths: Vec::new(),
        description: String::new(),
        input: serde_json::Value::Null,
        raw: serde_json::Value::Null,
    }
}

fn write_request(path: &Path) -> ApprovalRequest {
    ApprovalRequest {
        kind: RequestKind::FileChange,
        tool: "Write".into(),
        command: None,
        paths: vec![path.to_string_lossy().into_owned()],
        ..command("claude", "")
    }
}

/// A turn that writes `file` in the session directory.
fn writes(file: &'static str) -> Turn {
    Turn::editing("done", move |d: &Path| {
        std::fs::write(d.join(file), format!("{file}\n")).map_err(|e| e.to_string())
    })
}

/// A turn that asks `request`, then writes `file` if it was allowed.
fn asks_then_writes(request: ApprovalRequest, file: &'static str) -> Turn {
    Turn {
        approve: Some(request),
        ..writes(file)
    }
}

/// The plan: five independent steps (disjoint files) at low importance, so no reviewer
/// takes turns; the last one's verification can never pass.
fn plan() -> String {
    let step = |title: &str, file: &str, verify: &str| {
        json!({"title": title, "prompt": format!("write {file}"), "files": [file],
            "verify": verify, "size": "small", "importance": "low", "reason": "r"})
    };
    json!({"title": "Overnight", "steps": [
        step("routine", "s1.txt", "git --version"),
        step("failover", "s2.txt", "git --version"),
        step("critical", "s3.txt", "git --version"),
        step("outside", "s4.txt", "git --version"),
        step("stuck", "s5.txt", "git cat-file -e HEAD:never.txt"),
    ]})
    .to_string()
}

/// Everything the test holds on to.
struct Env {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    /// The home directory the policies and the sandbox protect.
    home: PathBuf,
    store: Store,
    service: Service,
    claude: FakeRuntime,
    codex: FakeRuntime,
}

/// The daemon's session specs, as `services` builds them, over a temporary OpenChef home
/// and user home.
fn session_deps(dir: &Path, paths: &Paths, queue: LateQueue, sandboxes: Sandboxes) -> SessionDeps {
    SessionDeps {
        sandboxes,
        exe: "/bin/openchef".into(),
        home: paths.home.clone(),
        env: Vec::new(),
        pools: BTreeMap::new(),
        policies: Policies {
            settings: dir.join("settings.toml"),
            home: dir.join("home"),
            private: vec![paths.state.clone()],
        },
        queue,
        classes: openchef_permissions::Classes::default(),
        tokens: crate::auth::Tokens::from_secret([7; 32]),
        chef_ready: Arc::default(),
        away: std::sync::Arc::new(crate::away::Away::in_memory(
            crate::away::AwayState::default(),
        )),
    }
}

fn agent(name: &str, runtime: &str, pool: &str) -> Agent {
    Agent {
        name: name.into(),
        runtime: runtime.into(),
        model: None,
        pool: pool.into(),
        effort: None,
    }
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    // Seatbelt and Landlock check real paths (macOS: /var is /private/var). Windows
    // canonical paths carry `\\?\`, which git cannot create worktrees under.
    let root = if cfg!(windows) {
        dir.path().to_path_buf()
    } else {
        std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("{e}"))
    };
    let repo = root.join("repo");
    let home = root.join("home");
    for d in [&repo, &home] {
        std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
    }
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "t@example.com"],
        &["config", "core.autocrlf", "false"],
        &["commit", "--quiet", "--allow-empty", "-m", "initial"],
    ] {
        git(&repo, args);
    }
    let paths = Paths::in_home(&root.join("oc")).unwrap_or_else(|e| panic!("{e}"));
    paths.ensure_dirs().unwrap_or_else(|e| panic!("{e}"));
    let store = Store::open(&paths.state)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let sandboxes = Sandboxes {
        exe: sandbox_helper(),
        home: home.clone(),
        paths: paths.clone(),
        private: vec![paths.state.clone()],
    };
    let queue = LateQueue::default();
    let session = Arc::new(session_deps(
        &root,
        &paths,
        queue.clone(),
        sandboxes.clone(),
    ));
    let spec_for: SpecFor = Arc::new(
        move |t: &Task, a: &Agent, role: AttemptRole, granted: Option<&openchef_store::Resume>| {
            session.spec(t, a, role, granted)
        },
    );
    let (claude, codex) = (
        FakeRuntime::new("claude", []),
        FakeRuntime::new("codex", []),
    );
    let mut runtimes: Runtimes = HashMap::new();
    runtimes.insert(
        "claude".into(),
        Arc::new(claude.clone()) as Arc<dyn DynRuntime>,
    );
    runtimes.insert(
        "codex".into(),
        Arc::new(codex.clone()) as Arc<dyn DynRuntime>,
    );
    let router = Arc::new(Ordered {
        agents: vec![
            agent("opus", "claude", "claude-max"),
            agent("gpt", "codex", "chatgpt-plus"),
        ],
        cooldown: None,
    });
    let mut cfg = EngineConfig::new(store.clone(), runtimes, router, spec_for, &paths.home);
    cfg.sleep = Some(Arc::new(|_| Box::pin(async {})));
    cfg.verify_env = openchef_engine::verify::minimal_env(std::env::vars_os(), &[]);
    cfg.confine_verify = Some(Arc::new(move |t: &Task| sandboxes.verify(t)));
    // One worker at a time keeps the scripted turns in step order; the steps are still
    // independent, each in its own worktree, integrated by the merge queue.
    cfg.limits.team_workers = 1;
    let service = Service::new(Deps {
        engine: cfg,
        event_dir: paths.sessions.clone(),
        default_permissions: None,
        on_fail: None,
        approval_timeout: None,
        chef_window: None,
        notify: None,
        tap: None,
        sandbox_check: Some(Arc::new(|| {
            openchef_sandbox::check()
                .map(|_| ())
                .map_err(|e| e.to_string())
        })),
    })
    .unwrap_or_else(|e| panic!("{e}"));
    queue.set(service.clone());
    Env {
        _dir: dir,
        repo,
        home,
        store,
        service,
        claude,
        codex,
    }
}

/// Waits for the first event of `id` that `want` accepts, replaying what already
/// happened; a viewer that fell behind watches again from the start.
async fn wait_for(s: &Service, id: &TaskId, what: &str, want: impl Fn(&Event) -> bool) -> Event {
    let found = tokio::time::timeout(PATIENCE, async {
        loop {
            let (past, mut sub) = s.watch(id, true).await.unwrap_or_else(|e| panic!("{e}"));
            if let Some(ev) = past.into_iter().find(|e| want(e)) {
                s.unwatch(&sub);
                return ev;
            }
            while let Some(ev) = sub.rx.recv().await {
                if want(&ev) {
                    s.unwatch(&sub);
                    return ev;
                }
            }
            assert!(sub.lagged(), "the events of {id} ended before {what}");
        }
    })
    .await;
    found.unwrap_or_else(|_| panic!("no {what} for {id} within {PATIENCE:?}"))
}

/// The task's status once it stops (done, needs attention, failed, cancelled).
async fn stopped(s: &Service, id: &TaskId) -> Event {
    wait_for(s, id, "stop", |e| {
        e.kind == EventKind::TaskStatus
            && e.status.as_deref().is_some_and(|st| {
                st.parse::<TaskStatus>().is_ok_and(|st| {
                    matches!(
                        st,
                        TaskStatus::Done
                            | TaskStatus::NeedsAttention
                            | TaskStatus::Failed
                            | TaskStatus::Cancelled
                    )
                })
            })
    })
    .await
}

fn report_steps(r: &Report) -> Vec<(u32, StepStatus)> {
    r.steps.iter().map(|s| (s.index, s.status)).collect()
}

/// The agents' turns, in step order (one team worker at a time).
fn script(e: &Env, outside: &Path) {
    e.claude.push([
        Turn::completed(plan()),
        // 1: a routine command, allowed while the user is away.
        asks_then_writes(command("claude", ROUTINE), "s1.txt"),
        // 2: the implementer's quota runs out; the other provider takes the step.
        Turn::failing(FailureKind::QuotaExhausted, "out of quota"),
        // 3: a critical command, deferred; the agent goes on without it.
        asks_then_writes(command("claude", CRITICAL), "s3.txt"),
        // 4: a file edit outside the workspace: the workspace invariant refuses it.
        asks_then_writes(write_request(outside), "s4.txt"),
        // 5: verification fails, the retry fails the same way: the step stagnates.
        writes("s5.txt"),
        Turn::completed("tried again"),
    ]);
    e.codex.push([
        // 2: the question is answered "away"; the agent states its assumption.
        Turn {
            ask: Some(Question {
                session: SessionRef {
                    runtime: "codex".into(),
                    id: String::new(),
                },
                text: QUESTION.into(),
                options: vec!["SQLite".into(), "Postgres".into()],
            }),
            text: ASSUMED.into(),
            ..writes("s2.txt")
        },
        // 5: the escalation to the other provider does not fix it either.
        Turn::completed("tried something else"),
    ]);
}

/// What the agents were told, and what the store recorded: nothing waited for a person.
async fn check_decisions(e: &Env, outside: &Path) {
    let decisions = e.claude.decisions();
    assert!(
        decisions.len() == 3 && decisions[0].allow && !decisions[1].allow,
        "{decisions:?}"
    );
    assert_eq!(decisions[1].message, DEFERRED, "critical: deferred");
    assert!(
        !decisions[2].allow && decisions[2].message.contains("invariant: workspace"),
        "a file edit outside is refused, sandboxed or not: {:?}",
        decisions[2]
    );
    let approvals = e
        .store
        .approvals(ApprovalFilter::default())
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(
        approvals
            .iter()
            .any(|a| a.kind == ApprovalKind::Question && a.answer.as_deref() == Some(AWAY)),
        "the question was answered away: {approvals:?}"
    );
    let settled: Vec<(String, ApprovalStatus, Option<DecidedBy>)> = approvals
        .into_iter()
        .map(|a| (a.summary, a.status, a.decided_by))
        .collect();
    assert!(
        settled
            .iter()
            .all(|(_, _, by)| *by == Some(DecidedBy::Unattended)),
        "nothing waited for a person: {settled:?}"
    );
    let has = |summary: &str, status: ApprovalStatus| {
        settled
            .iter()
            .any(|(s, st, _)| s.contains(summary) && *st == status)
    };
    assert!(has(ROUTINE, ApprovalStatus::Allowed), "{settled:?}");
    assert!(has(CRITICAL, ApprovalStatus::Deferred), "{settled:?}");
    assert!(has(QUESTION, ApprovalStatus::Answered), "{settled:?}");
    assert!(
        !has(&outside.to_string_lossy(), ApprovalStatus::Deferred),
        "{settled:?}"
    );
}

/// The report: steps, the failover, and what was granted, deferred and assumed.
fn check_report(report: &Report) {
    assert!(report.unattended && report.status == TaskStatus::NeedsAttention);
    let steps = report_steps(report);
    assert_eq!(
        steps[..4],
        [
            (1, StepStatus::Verified),
            (2, StepStatus::Verified),
            (3, StepStatus::Verified),
            (4, StepStatus::Verified),
        ],
        "the independent steps finished: {steps:?}"
    );
    assert!(
        steps.len() == 5 && steps[4].1 != StepStatus::Verified,
        "{steps:?}"
    );
    assert!(
        report
            .failovers
            .iter()
            .any(|f| f.step == 2 && f.from == "opus" && f.to.as_deref() == Some("gpt")),
        "{:?}",
        report.failovers
    );
    assert!(
        report
            .granted
            .iter()
            .any(|g| g.summary == ROUTINE && g.by == DecidedBy::Unattended),
        "{:?}",
        report.granted
    );
    let open: Vec<&str> = report
        .deferred
        .iter()
        .filter(|d| d.state == DeferredState::Open)
        .map(|d| d.summary.as_str())
        .collect();
    assert_eq!(
        open,
        [CRITICAL],
        "only the critical command waits for the user"
    );
    assert!(open.contains(&CRITICAL), "{open:?}");
    let assumed = report
        .assumptions
        .as_ref()
        .unwrap_or_else(|| panic!("no assumptions in the report"));
    assert!(
        assumed
            .questions
            .iter()
            .any(|q| q.question == QUESTION && q.agent == "gpt"),
        "{assumed:?}"
    );
    assert!(
        assumed
            .final_answers
            .iter()
            .any(|a| a.excerpt.starts_with("Assumed SQLite")),
        "{assumed:?}"
    );
}

/// Later, the user approves the deferred request: the agent that asked completes it,
/// the step is verified again and the work committed with the request's trailer.
async fn approve_later(e: &Env, id: &TaskId, report: &Report) {
    let deferred = report
        .deferred
        .iter()
        .find(|d| d.summary == CRITICAL)
        .unwrap_or_else(|| panic!("{CRITICAL} was not deferred"))
        .id;
    e.claude.push([asks_then_writes(
        command("claude", CRITICAL),
        "s3-pushed.txt",
    )]);
    e.service
        .approve_deferred(deferred)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let finished = wait_for(&e.service, id, "deferred turn", |ev| {
        ev.kind == EventKind::DeferredFinished
    })
    .await;
    assert_eq!(
        finished.status.as_deref(),
        Some("committed"),
        "{:?}",
        finished.message
    );
    // `deferred_finished` comes before the task's status is restored; the status
    // event follows the restore (#192).
    let restored = format!("request {deferred} done");
    let _status = wait_for(&e.service, id, "the restored status", |ev| {
        ev.kind == EventKind::TaskStatus
            && ev
                .message
                .as_deref()
                .is_some_and(|m| m.starts_with(&restored))
    })
    .await;
    let last = e.claude.decisions();
    assert!(
        last.len() == 4 && last[3].allow,
        "allowed without asking: {last:?}"
    );
    let branch = format!("openchef/{id}");
    let files = git(&e.repo, &["ls-tree", "-r", "--name-only", &branch]);
    for f in ["s1.txt", "s2.txt", "s3-pushed.txt"] {
        assert!(
            files.lines().any(|l| l == f),
            "{f} not on {branch}: {files}"
        );
    }
    let log = git(&e.repo, &["log", "--format=%B", &branch]);
    assert!(
        log.contains(&format!("Deferred-Approval: {deferred}")),
        "{log}"
    );
    let after = e
        .service
        .report(id)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    assert!(
        after
            .deferred
            .iter()
            .any(|d| d.id == deferred && d.state == DeferredState::Approved),
        "{:?}",
        after.deferred
    );
    assert_eq!(
        after.status,
        TaskStatus::NeedsAttention,
        "the stuck step still needs the user"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn overnight_pipeline_finishes_without_the_user() {
    let sandbox = sandboxed();
    let e = env().await;
    let outside = e.home.join("notes.txt");
    script(&e, &outside);
    let task = e
        .service
        .pipeline(
            RunRequest {
                prompt: "build the cache overnight".into(),
                dir: e.repo.clone(),
                importance: Some(Importance::Low),
                sandbox,
                mode: Some(Mode::Team),
                unattended: true,
                ..RunRequest::default()
            },
            true,
        )
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    let id = task.id.clone();
    let parked = stopped(&e.service, &id).await;
    assert_eq!(
        parked.status.as_deref(),
        Some(TaskStatus::NeedsAttention.as_str()),
        "only the stuck step parks the task: {:?}",
        parked.message
    );
    check_decisions(&e, &outside).await;
    let report = e
        .service
        .report(&id)
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    check_report(&report);
    assert_eq!(
        e.claude.remaining(),
        0,
        "every claude turn was played, so the next one is the deferred turn's"
    );
    approve_later(&e, &id, &report).await;
    e.service
        .stop(Duration::from_secs(10))
        .await
        .unwrap_or_else(|err| panic!("{err}"));
    e.store.close().await.unwrap_or_else(|err| panic!("{err}"));
}
