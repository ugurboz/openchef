//! The report a user reads on return (§21.4, R7.4): assembled from a store fixture and
//! an event log, every section and none, and the desktop notification an unattended
//! task's final state sends once.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm,
    clippy::many_single_char_names,
    // The fixture writes one task's whole history, and its test reads every section.
    clippy::too_many_lines,
    clippy::too_many_arguments
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openchef_core::{
    ApprovalKind, ApprovalStatus, AttemptRole, AttemptStatus, Backend, ChefMoveKind, DecidedBy,
    Decision, Importance, Kind, Mode, PermissionMode, Step, StepStatus, Task, TaskId, TaskStatus,
    Workspace,
};
use openchef_engine::service::{
    DeferredState, Deps, Merge, Report, RunRequest, Service, Verification,
};
use openchef_engine::{Agent, Config, DynRuntime, Event, EventKind, Ordered, Runtimes};
use openchef_fake::{FakeRuntime, Turn};
use openchef_runtime::{
    ApprovalRequest, Approver, ApproverError, BoxFuture, EventBody, FailureKind, Question,
    SessionSpec, TurnResult,
};
use openchef_store::{
    FindingRow, NewApproval, NewAttempt, OpenOptions, StepChange, Store, TaskChange,
};
use time::OffsetDateTime;
use time::macros::datetime;
use tokio_util::sync::CancellationToken;

struct AllowAll;

impl Approver for AllowAll {
    fn approve(
        &self,
        _: ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<openchef_runtime::Decision, ApproverError>> {
        Box::pin(async { Ok(openchef_runtime::Decision::allow()) })
    }

    fn answer(
        &self,
        _: Question,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, ApproverError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

const BASE: OffsetDateTime = datetime!(2026-11-30 22:00 UTC);

/// The notifications sent: title, body.
type Told = Arc<Mutex<Vec<(String, String)>>>;

struct Env {
    dir: tempfile::TempDir,
    repo: PathBuf,
    store: Store,
    claude: FakeRuntime,
}

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository and a store whose clock moves one minute per reading, so the
/// fixture's times are known.
async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "t@example.com"],
        &["commit", "--quiet", "--allow-empty", "-m", "initial"],
    ] {
        git(&repo, args);
    }
    let minutes = Arc::new(AtomicI64::new(0));
    let store = Store::open_with(
        &dir.path().join("state.db"),
        OpenOptions {
            migrations: None,
            clock: Some(Arc::new(move || {
                BASE + time::Duration::minutes(minutes.fetch_add(1, Ordering::SeqCst))
            })),
        },
    )
    .await
    .unwrap();
    Env {
        dir,
        repo,
        store,
        claude: FakeRuntime::new("claude", []),
    }
}

impl Env {
    fn service(&self, told: Option<&Told>) -> Service {
        let mut runtimes: Runtimes = HashMap::new();
        runtimes.insert(
            "claude".into(),
            Arc::new(self.claude.clone()) as Arc<dyn DynRuntime>,
        );
        let router = Arc::new(Ordered {
            agents: vec![Agent {
                name: "opus".into(),
                runtime: "claude".into(),
                model: None,
                pool: "claude-max".into(),
                effort: None,
            }],
            cooldown: None,
        });
        let spec_for: openchef_engine::SpecFor = Arc::new(
            |_: &Task,
             _: &Agent,
             _: AttemptRole,
             _: Option<&openchef_store::Resume>,
             _: Option<&str>| {
                Ok(SessionSpec {
                    dir: PathBuf::new(),
                    model: None,
                    effort: None,
                    mode: PermissionMode::Manual,
                    deny_rules: Vec::new(),
                    ask_rules: Vec::new(),
                    web_access: false,
                    own_setup: false,
                    env: Vec::new(),
                    approver: Arc::new(AllowAll),
                    ask_user: None,
                    log_path: None,
                    on_spawn: None,
                    confine: None,
                    read_dirs: Vec::new(),
                })
            },
        );
        let mut cfg = Config::new(
            self.store.clone(),
            runtimes,
            router,
            spec_for,
            self.dir.path(),
        );
        cfg.sleep = Some(Arc::new(|_| Box::pin(async {})));
        cfg.verify_env = openchef_engine::verify::minimal_env(std::env::vars_os(), &[]);
        let notify = told.map(|told| {
            let told = Arc::clone(told);
            Arc::new(move |title: &str, body: &str| {
                told.lock()
                    .unwrap()
                    .push((title.to_owned(), body.to_owned()));
            }) as openchef_engine::service::Notify
        });
        Service::new(Deps {
            engine: cfg,
            event_dir: self.events_dir(),
            default_permissions: None,
            on_fail: None,
            approval_timeout: None,
            chef_window: None,
            notify,
            tap: None,
            sandbox_check: None,
        })
        .unwrap()
    }

    fn events_dir(&self) -> PathBuf {
        self.dir.path().join("sessions")
    }

    /// Writes the task's event log as the engine would have.
    fn write_events(&self, id: &TaskId, events: &[Event]) {
        let path = self.events_dir().join(id.as_str()).join("events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: String = events
            .iter()
            .map(|e| serde_json::to_string(e).unwrap() + "\n")
            .collect();
        std::fs::write(path, text).unwrap();
    }
}

fn step(index: u32, title: &str, verify: Option<&str>) -> Step {
    Step {
        task_id: "aaaaaaaaa1".parse().unwrap(),
        index,
        title: title.into(),
        prompt: title.into(),
        files: Vec::new(),
        builds_on: Vec::new(),
        cli: None,
        verify: verify.map(Into::into),
        importance: Importance::Normal,
        status: StepStatus::Pending,
        retries: 0,
        verified_commit: None,
        updated_at: BASE,
    }
}

fn ev(id: &TaskId, minute: i64, kind: EventKind) -> Event {
    Event::new(id, BASE + time::Duration::minutes(minute), kind)
}

fn status_ev(id: &TaskId, minute: i64, status: TaskStatus, message: &str) -> Event {
    let mut e = ev(id, minute, EventKind::TaskStatus);
    e.status = Some(status.to_string());
    e.message = Some(message.into());
    e
}

fn verified(id: &TaskId, minute: i64, step: u32, exit: i32) -> Event {
    let mut e = ev(id, minute, EventKind::VerifyFinished);
    e.step = Some(step);
    e.verify = Some(openchef_engine::verify::Outcome {
        passed: exit == 0,
        exit_code: Some(exit),
        timed_out: false,
        output: String::new(),
        truncated: false,
        duration: Duration::from_secs(1),
    });
    e
}

fn answered(id: &TaskId, minute: i64, attempt: i64, text: &str) -> Event {
    let mut e = ev(id, minute, EventKind::Agent);
    e.step = Some(1);
    e.attempt = Some(attempt);
    e.agent = Some("gpt".into());
    e.runtime = Some(openchef_runtime::Event {
        at: BASE,
        body: EventBody::TurnCompleted(TurnResult {
            final_text: text.into(),
            structured: None,
            usage: openchef_runtime::Usage::default(),
            denials: 0,
            models: Vec::new(),
            duration: Duration::from_secs(1),
            context_tokens: None,
        }),
    });
    e
}

fn ask(
    id: &TaskId,
    agent: &str,
    kind: ApprovalKind,
    tool: Option<&str>,
    summary: &str,
) -> NewApproval {
    NewApproval {
        task_id: Some(id.clone()),
        conversation: None,
        agent: agent.into(),
        kind,
        tool: tool.map(Into::into),
        summary: summary.into(),
        options: Vec::new(),
        request: None,
        expires_at: None,
        chef: false,
    }
}

fn decision(status: ApprovalStatus, by: DecidedBy, answer: Option<&str>) -> Decision {
    Decision {
        status,
        answer: answer.map(Into::into),
        decided_by: by,
    }
}

fn finding(
    id: &TaskId,
    phase: &str,
    step: u32,
    round: u32,
    f: &str,
    sev: &str,
    status: &str,
    note: Option<&str>,
) -> FindingRow {
    FindingRow {
        id: 0,
        task_id: id.clone(),
        step_index: step,
        phase: phase.into(),
        round,
        attempt_id: None,
        finding: f.into(),
        severity: sev.into(),
        file: Some("src/limit.rs".into()),
        line: Some(12),
        contract: None,
        claim: format!("{f} is wrong"),
        evidence: "e".into(),
        fix: "f".into(),
        status: status.into(),
        note: note.map(Into::into),
    }
}

/// An unattended pipeline that went through everything the report shows: a failover,
/// a quota wait, requests granted, deferred (open, approved, rejected), a question
/// answered away, review and audit findings, and a done branch to merge.
async fn eventful(e: &Env) -> TaskId {
    let id: TaskId = "aaaaaaaaa1".parse().unwrap();
    let s = &e.store;
    let task = Task {
        id: id.clone(),
        kind: Kind::Pipeline,
        status: TaskStatus::Planning,
        prompt: "Add rate limiting\n\nper client".into(),
        repo_root: e.repo.clone(),
        workspace: Workspace::Git,
        base_commit: None,
        mode: Mode::Isolated,
        backend: Backend::Local,
        importance: Importance::High,
        plan_approved_by_user: false,
        conversation: None,
        verify: None,
        agent_pin: None,
        model_pin: None,
        needs: Vec::new(),
        council: false,
        chef_pick: false,
        base_branch: None,
        unattended: true,
        permissions: PermissionMode::Manual,
        branch: None,
        worktree: None,
        resume_at: None,
        reason: None,
        created_at: BASE,
        updated_at: BASE,
    };
    s.create_task(task, Vec::new()).await.unwrap();
    s.set_plan(
        &id,
        vec![
            step(1, "Add the limiter", Some("cargo test")),
            step(2, "Document it", None),
        ],
    )
    .await
    .unwrap();
    let to = |from, to| s.transition_task(&id, from, to, TaskChange::default());
    to(TaskStatus::Planning, TaskStatus::AwaitingApproval)
        .await
        .unwrap();
    to(TaskStatus::AwaitingApproval, TaskStatus::Running)
        .await
        .unwrap();
    s.set_workspace(
        &id,
        "openchef/aaaaaaaaa1",
        &e.dir.path().join("wt"),
        "0123456789abcdef",
        None,
    )
    .await
    .unwrap();
    s.transition_step(
        &id,
        1,
        StepStatus::Pending,
        StepStatus::Running,
        StepChange::default(),
    )
    .await
    .unwrap();
    let attempt = |agent: &str, role: AttemptRole, step_index: u32| NewAttempt {
        task_id: id.clone(),
        step_index,
        role,
        agent: agent.into(),
        runtime: "claude".into(),
        model: String::new(),
        pool: "p".into(),
    };
    let opus = s
        .start_attempt(attempt("opus", AttemptRole::Implement, 1))
        .await
        .unwrap();
    s.end_attempt(opus.id, AttemptStatus::FailedOver, "quota_exhausted")
        .await
        .unwrap();
    let gpt = s
        .start_attempt(attempt("gpt", AttemptRole::Implement, 1))
        .await
        .unwrap();
    let away = Some("The user is away. Make the most reasonable assumption.");
    s.record_approval(
        ask(
            &id,
            "gpt",
            ApprovalKind::Question,
            None,
            "Per IP or per token?",
        ),
        decision(ApprovalStatus::Answered, DecidedBy::Unattended, away),
        None,
    )
    .await
    .unwrap();
    let routine = Some("routine while the user was away");
    s.record_approval(
        ask(
            &id,
            "gpt",
            ApprovalKind::Command,
            Some("Bash"),
            "cargo test",
        ),
        decision(ApprovalStatus::Allowed, DecidedBy::Unattended, routine),
        None,
    )
    .await
    .unwrap();
    s.record_approval(
        ask(
            &id,
            "gpt",
            ApprovalKind::Command,
            Some("Bash"),
            "npm run lint",
        ),
        decision(ApprovalStatus::Allowed, DecidedBy::Chef, None),
        None,
    )
    .await
    .unwrap();
    // The user allowed this one while it waited: not OpenChef's, not deferred.
    let waited = s
        .create_approval(ask(&id, "gpt", ApprovalKind::Command, Some("Bash"), "ls"))
        .await
        .unwrap();
    s.decide_approval(
        waited.id,
        decision(ApprovalStatus::Allowed, DecidedBy::User, None),
    )
    .await
    .unwrap();
    let network = Some("critical while the user was away: network");
    for summary in ["git push origin main", "curl https://example.com"] {
        s.record_approval(
            ask(&id, "gpt", ApprovalKind::Command, Some("Bash"), summary),
            decision(ApprovalStatus::Deferred, DecidedBy::Unattended, network),
            Some(gpt.id),
        )
        .await
        .unwrap();
    }
    let rejected = s
        .approvals(openchef_store::ApprovalFilter {
            task: Some(id.clone()),
            deferred: true,
            ..openchef_store::ApprovalFilter::default()
        })
        .await
        .unwrap()[1]
        .id;
    s.reject_deferred(rejected, Some("not tonight".into()))
        .await
        .unwrap();
    // Settled by the user the moment it was recorded: it has a deferred request's
    // timestamps but was never deferred, so the report does not list it (#131).
    s.record_approval(
        ask(&id, "gpt", ApprovalKind::Command, Some("Bash"), "npm ci"),
        decision(ApprovalStatus::Allowed, DecidedBy::User, None),
        Some(gpt.id),
    )
    .await
    .unwrap();
    // Approved later (R7.2) once the task has stopped, below.
    let left_pad = s
        .record_approval(
            ask(
                &id,
                "gpt",
                ApprovalKind::Command,
                Some("Bash"),
                "npm install left-pad",
            ),
            decision(ApprovalStatus::Deferred, DecidedBy::Unattended, network),
            Some(gpt.id),
        )
        .await
        .unwrap();
    s.record_findings(vec![
        finding(&id, "review", 1, 1, "F1", "blocker", "open", None),
        finding(
            &id,
            "review",
            1,
            1,
            "F2",
            "major",
            "disputed",
            Some("the test covers it"),
        ),
        finding(&id, "review", 1, 2, "F1", "blocker", "fixed", None),
        finding(&id, "audit", 0, 1, "A1", "major", "open", None),
    ])
    .await
    .unwrap();
    s.transition_step(
        &id,
        1,
        StepStatus::Running,
        StepStatus::Verified,
        StepChange {
            verified_commit: Some("1111111aaaa".into()),
            count_retry: false,
        },
    )
    .await
    .unwrap();
    s.end_attempt(gpt.id, AttemptStatus::Succeeded, "")
        .await
        .unwrap();
    s.transition_task(
        &id,
        TaskStatus::Running,
        TaskStatus::WaitingQuota,
        TaskChange {
            reason: Some("every pool is exhausted".into()),
            resume_at: Some(BASE + time::Duration::hours(3)),
            ..TaskChange::default()
        },
    )
    .await
    .unwrap();
    to(TaskStatus::WaitingQuota, TaskStatus::Running)
        .await
        .unwrap();
    s.transition_step(
        &id,
        2,
        StepStatus::Pending,
        StepStatus::Running,
        StepChange::default(),
    )
    .await
    .unwrap();
    let doc = StepChange {
        verified_commit: Some("2222222bbbb".into()),
        count_retry: false,
    };
    s.transition_step(&id, 2, StepStatus::Running, StepStatus::Verified, doc)
        .await
        .unwrap();
    to(TaskStatus::Running, TaskStatus::Done).await.unwrap();
    s.approve_deferred(left_pad.id).await.unwrap();
    s.end_resume(
        &id,
        TaskStatus::Running,
        openchef_store::ResumeEnd::Finished,
    )
    .await
    .unwrap();
    e.write_events(
        &id,
        &[
            status_ev(&id, 0, TaskStatus::Running, "plan approved"),
            verified(&id, 30, 1, 1),
            answered(
                &id,
                31,
                gpt.id,
                "Implemented the limiter.\nI assumed limits are per IP.\nTests pass.",
            ),
            verified(&id, 32, 1, 0),
            status_ev(&id, 40, TaskStatus::WaitingQuota, "every pool is exhausted"),
            status_ev(&id, 190, TaskStatus::Running, "quota reset; resuming"),
            status_ev(&id, 200, TaskStatus::Done, ""),
        ],
    );
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn report_covers_every_section() {
    let e = env().await;
    let id = eventful(&e).await;
    // #167: Chef's moves while the task ran are listed, in order; one from before it
    // is not.
    let t = e.store.task(&id).await.unwrap();
    let second = time::Duration::seconds(1);
    for (at, kind, from, to, why) in [
        (
            t.created_at - time::Duration::hours(1),
            ChefMoveKind::BackHome,
            "gem (opus)",
            "chef (opus, medium)",
            "before",
        ),
        (
            t.created_at + second,
            ChefMoveKind::Successor,
            "chef (opus, medium)",
            "gem (opus)",
            "claude-max ran out of quota",
        ),
        (
            t.created_at + second * 2,
            ChefMoveKind::LadderStep,
            "gem (opus)",
            "gem (opus, low)",
            "gemini has 12 % left",
        ),
    ] {
        let m = openchef_store::ChefMove {
            at,
            kind,
            from: from.into(),
            to: to.into(),
            why: why.into(),
        };
        e.store.record_chef_move(m).await.unwrap();
    }
    let s = e.service(None);
    let r = s.report(&id).await.unwrap();
    let moves: Vec<(ChefMoveKind, &str, &str)> = r
        .chef_moves
        .iter()
        .map(|m| (m.kind, m.from.as_str(), m.to.as_str()))
        .collect();
    assert_eq!(
        moves,
        [
            (ChefMoveKind::Successor, "chef (opus, medium)", "gem (opus)"),
            (ChefMoveKind::LadderStep, "gem (opus)", "gem (opus, low)"),
        ]
    );
    let json = serde_json::to_value(&r).unwrap();
    assert_eq!(json["chefMoves"][0]["kind"], "successor", "{json}");
    assert_eq!(json["chefMoves"][1]["kind"], "ladder_step", "{json}");
    assert_eq!(
        (r.title.as_str(), r.status, r.unattended),
        ("Add rate limiting", TaskStatus::Done, true)
    );
    assert_eq!(r.steps.len(), 2);
    assert_eq!(
        r.steps[0].verification,
        Some(Verification {
            passed: true,
            exit_code: Some(0),
            timed_out: false,
            runs: 2
        })
    );
    assert_eq!(r.steps[0].commit.as_deref(), Some("1111111aaaa"));
    assert_eq!(r.steps[1].verification, None, "step 2 has no verification");
    assert_eq!(r.failovers.len(), 1);
    let f = &r.failovers[0];
    assert_eq!(
        (
            f.from.as_str(),
            f.to.as_deref(),
            f.outcome.as_deref(),
            f.role
        ),
        (
            "opus",
            Some("gpt"),
            Some("quota_exhausted"),
            AttemptRole::Implement
        )
    );
    assert_eq!(r.quota_waits.len(), 1);
    assert_eq!(
        (r.quota_waits[0].from, r.quota_waits[0].until),
        (
            BASE + time::Duration::minutes(40),
            Some(BASE + time::Duration::minutes(190))
        )
    );
    let granted: Vec<(&str, DecidedBy)> = r
        .granted
        .iter()
        .map(|g| (g.summary.as_str(), g.by))
        .collect();
    assert_eq!(
        granted,
        [
            ("cargo test", DecidedBy::Unattended),
            ("npm run lint", DecidedBy::Chef)
        ]
    );
    let deferred: Vec<(&str, DeferredState)> = r
        .deferred
        .iter()
        .map(|d| (d.summary.as_str(), d.state))
        .collect();
    assert_eq!(
        deferred,
        [
            ("git push origin main", DeferredState::Open),
            ("curl https://example.com", DeferredState::Rejected),
            ("npm install left-pad", DeferredState::Approved),
        ]
    );
    assert!(
        r.deferred[1]
            .note
            .as_deref()
            .is_some_and(|n| n.contains("not tonight") && n.contains("network"))
    );
    let a = r.assumptions.as_ref().expect("assumptions");
    assert_eq!(a.questions.len(), 1);
    assert_eq!(
        (a.questions[0].agent.as_str(), a.questions[0].step),
        ("gpt", Some(1))
    );
    assert_eq!(a.final_answers.len(), 1);
    assert_eq!(
        a.final_answers[0].excerpt,
        "I assumed limits are per IP.\nTests pass."
    );
    let findings: Vec<(&str, &str, &str)> = r
        .findings
        .iter()
        .map(|f| (f.phase.as_str(), f.id.as_str(), f.status.as_str()))
        .collect();
    assert_eq!(
        findings,
        [
            ("review", "F1", "fixed"),
            ("review", "F2", "disputed"),
            ("audit", "A1", "open")
        ],
        "each finding in its last round, by phase"
    );
    assert_eq!(
        r.merge,
        Some(Merge::Branch {
            branch: "openchef/aaaaaaaaa1".into(),
            command: "openchef merge aaaaaaaaa1".into()
        })
    );
    assert_eq!(
        r.notification(),
        "Add rate limiting: done — 1 deferred, 1 assumption (openchef report aaaaaaaaa1)"
    );
    let text = r.lines().join("\n");
    for section in [
        "\nSteps\n",
        "\nFailovers\n",
        "\nQuota waits\n",
        "\nChef's moves\n",
        "\nApproved by OpenChef\n",
        "\nDeferred\n",
        "\nAssumptions (questions answered while you were away)\n",
        "\nFindings\n",
        "\nMerge\n",
    ] {
        assert!(text.contains(section), "no {section:?} in\n{text}");
    }
    assert!(
        !text.contains("\"ls\"") && !text.contains(": ls"),
        "a request the user allowed is not OpenChef's:\n{text}"
    );
    let took =
        text.find("took over: chef (opus, medium) → gem (opus) (claude-max ran out of quota)");
    let less = text.find("spent less: gem (opus) → gem (opus, low) (gemini has 12 % left)");
    assert!(took.is_some_and(|a| less.is_some_and(|b| a < b)), "{text}");
    // The wire form reads back as the same report.
    let back: Report = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
    assert_eq!(back, r);
    s.stop(Duration::from_secs(10)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_sections_are_left_out() {
    let e = env().await;
    let s = e.service(None);
    e.claude
        .push([Turn::failing(FailureKind::Auth, "token expired")]);
    let t = s
        .run(RunRequest {
            prompt: "fix it".into(),
            dir: e.repo.clone(),
            ..RunRequest::default()
        })
        .await
        .unwrap();
    wait_status(&e.store, &t.id, TaskStatus::NeedsAttention).await;
    let r = s.report(&t.id).await.unwrap();
    assert!(
        r.failovers.is_empty()
            && r.quota_waits.is_empty()
            && r.granted.is_empty()
            && r.deferred.is_empty()
            && r.assumptions.is_none()
            && r.findings.is_empty()
            && r.merge.is_none(),
        "{r:?}"
    );
    let lines = r.lines();
    assert_eq!(lines[1], "needs attention");
    assert!(lines[2].starts_with("reason: "), "{lines:?}");
    assert_eq!(
        &lines[3..],
        ["", "Steps", "  1 fix it — failed"],
        "{lines:?}"
    );
    let json = serde_json::to_value(&r).unwrap();
    let keys: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["reason", "status", "steps", "task", "title"]);
    s.stop(Duration::from_secs(10)).await.unwrap();
}

async fn wait_status(store: &Store, id: &TaskId, status: TaskStatus) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let t = store.task(id).await.unwrap();
        if t.status == status {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "task {id} is {}; want {status}",
            t.status
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_told(told: &Told, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while told.lock().unwrap().len() < n {
        assert!(
            Instant::now() < deadline,
            "notifications: {:?}",
            told.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn idle(s: &Service, id: &TaskId) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.get(id).await.unwrap().driving {
        assert!(Instant::now() < deadline, "task {id} still driven");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn write_file(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("out.txt"), "x\n").map_err(|e| e.to_string())
}

/// §21.4: each final state of an unattended task is told once (needs attention, then
/// done after a retry); an attended task is never told.
#[tokio::test(flavor = "multi_thread")]
async fn unattended_final_states_notify_once_each() {
    let e = env().await;
    let told: Told = Arc::new(Mutex::new(Vec::new()));
    let s = e.service(Some(&told));
    let request = |unattended: bool| RunRequest {
        prompt: "add out.txt".into(),
        dir: e.repo.clone(),
        unattended,
        ..RunRequest::default()
    };

    e.claude
        .push([Turn::failing(FailureKind::Auth, "token expired")]);
    let attended = s.run(request(false)).await.unwrap();
    wait_status(&e.store, &attended.id, TaskStatus::NeedsAttention).await;
    idle(&s, &attended.id).await;

    e.claude
        .push([Turn::failing(FailureKind::Auth, "token expired")]);
    let t = s.run(request(true)).await.unwrap();
    wait_told(&told, 1).await;
    idle(&s, &t.id).await;
    e.claude.push([Turn::editing("done", write_file)]);
    s.retry(&t.id).await.unwrap();
    wait_told(&told, 2).await;
    idle(&s, &t.id).await;
    assert_eq!(
        *told.lock().unwrap(),
        [
            (
                "OpenChef".to_owned(),
                format!("add out.txt: needs attention (openchef report {})", t.id)
            ),
            (
                "OpenChef".to_owned(),
                format!("add out.txt: done (openchef report {})", t.id)
            ),
        ],
        "one notification per final state, none for the attended task"
    );
    s.stop(Duration::from_secs(10)).await.unwrap();
}
