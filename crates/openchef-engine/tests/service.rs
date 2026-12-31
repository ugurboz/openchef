//! Ported from `internal/service/{service,events}_test.go`: the service over a real
//! store and git repository with scripted runtimes, and the event log.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use openchef_core::StateMachine as _;
use openchef_core::{
    Approval, ApprovalKind, ApprovalStatus, DecidedBy, PermissionMode, Task, TaskId, TaskStatus,
};
use openchef_engine::service::{
    AskRequest, Deps, Error, EventLog, RunRequest, SUBSCRIBER_BUFFER, Service, title,
};
use openchef_engine::{Agent, Config, DynRuntime, Event, EventKind, Ordered, Runtimes, Sink};
use openchef_fake::{FakeRuntime, Turn};
use openchef_runtime::{
    ApprovalRequest, Approver, ApproverError, BoxFuture, Decision, Failure, FailureKind, Question,
    SessionSpec,
};
use openchef_store::{ApprovalFilter, Store};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

/// How long a test waits for the service to reach a state before it fails. The bound
/// only turns a hang into a failure: waits return as soon as the state is reached. A
/// pipeline makes dozens of git and process calls, and a loaded runner (Windows CI, the
/// stress job) ran them three times slower than usual and passed 10 s (#122).
const WAIT: Duration = Duration::from_secs(60);

struct AllowAll;

impl Approver for AllowAll {
    fn approve(
        &self,
        _: ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<Decision, ApproverError>> {
        Box::pin(async { Ok(Decision::allow()) })
    }

    fn answer(
        &self,
        _: Question,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, ApproverError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

struct Env {
    dir: tempfile::TempDir,
    repo: PathBuf,
    store: Store,
    claude: FakeRuntime,
    codex: FakeRuntime,
    /// A third provider; only [`Env::three_providers`] routes to it.
    agy: FakeRuntime,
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
    let store = Store::open(&dir.path().join("state.db")).await.unwrap();
    Env {
        dir,
        repo,
        store,
        claude: FakeRuntime::new("claude", []),
        codex: FakeRuntime::new("codex", []),
        agy: FakeRuntime::new("agy", []),
    }
}

impl Env {
    /// Moves the store to a clock that runs the returned number of days ahead.
    async fn clocked(&mut self) -> (Arc<std::sync::atomic::AtomicI64>, openchef_engine::Clock) {
        let ahead = Arc::new(std::sync::atomic::AtomicI64::new(0));
        let clock: openchef_engine::Clock = {
            let ahead = Arc::clone(&ahead);
            Arc::new(move || {
                let days = ahead.load(std::sync::atomic::Ordering::SeqCst);
                OffsetDateTime::now_utc() + time::Duration::days(days)
            })
        };
        self.store = Store::open_with(
            &self.dir.path().join("clocked.db"),
            openchef_store::OpenOptions {
                migrations: None,
                clock: Some(Arc::clone(&clock)),
            },
        )
        .await
        .unwrap();
        (ahead, clock)
    }

    /// A service over the env's store and fakes (a new one per "daemon").
    fn service_with(
        &self,
        default_permissions: Option<openchef_engine::service::DefaultPermissions>,
    ) -> Service {
        self.service_deps(|d| d.default_permissions = default_permissions)
    }

    /// A service whose deps `tweak` adjusts.
    fn service_deps(&self, tweak: impl FnOnce(&mut Deps)) -> Service {
        let mut runtimes: Runtimes = HashMap::new();
        runtimes.insert(
            "claude".into(),
            Arc::new(self.claude.clone()) as Arc<dyn DynRuntime>,
        );
        runtimes.insert(
            "codex".into(),
            Arc::new(self.codex.clone()) as Arc<dyn DynRuntime>,
        );
        runtimes.insert(
            "agy".into(),
            Arc::new(self.agy.clone()) as Arc<dyn DynRuntime>,
        );
        let router = Arc::new(Ordered {
            agents: vec![
                Agent {
                    name: "opus".into(),
                    runtime: "claude".into(),
                    model: None,
                    pool: "claude-max".into(),
                    effort: None,
                },
                Agent {
                    name: "gpt".into(),
                    runtime: "codex".into(),
                    model: None,
                    pool: "chatgpt-plus".into(),
                    effort: None,
                },
            ],
            cooldown: None,
        });
        let spec_for: openchef_engine::SpecFor =
            Arc::new(|_: &Task, _: &Agent, _: openchef_core::AttemptRole, _, _| {
                Ok(SessionSpec {
                    dir: PathBuf::new(),
                    model: None,
                    effort: None,
                    mode: PermissionMode::Manual,
                    deny_rules: Vec::new(),
                    ask_rules: Vec::new(),
                    web_access: false,
                    own_setup: None,
                    env: Vec::new(),
                    approver: Arc::new(AllowAll),
                    ask_user: None,
                    log_path: None,
                    on_spawn: None,
                    confine: None,
                    read_dirs: Vec::new(),
                })
            });
        let mut cfg = Config::new(
            self.store.clone(),
            runtimes,
            router,
            spec_for,
            self.dir.path(),
        );
        cfg.sleep = Some(Arc::new(|_| Box::pin(async {})));
        // As the daemon does: verification finds its tools (`cmd.exe` has no default PATH).
        cfg.verify_env = openchef_engine::verify::minimal_env(std::env::vars_os(), &[]);
        let mut deps = Deps {
            engine: cfg,
            event_dir: self.dir.path().join("sessions"),
            default_permissions: None,
            on_fail: None,
            approval_timeout: None,
            chef_window: None,
            notify: None,
            tap: None,
            sandbox_check: None,
        };
        tweak(&mut deps);
        Service::new(deps).unwrap()
    }

    fn service(&self) -> Service {
        self.service_with(None)
    }

    /// A service whose router also has `gem` on agy (pool `gemini`): a third provider for
    /// a second critic or an arbiter.
    fn three_providers(&self) -> Service {
        self.three_providers_with(|_| {})
    }

    /// [`Env::three_providers`] with `tweak` applied to the deps.
    fn three_providers_with(&self, tweak: impl FnOnce(&mut Deps)) -> Service {
        self.service_deps(|d| {
            let agent = |name: &str, runtime: &str, pool: &str| Agent {
                name: name.into(),
                runtime: runtime.into(),
                model: None,
                pool: pool.into(),
                effort: None,
            };
            d.engine.router = Arc::new(Ordered {
                agents: vec![
                    agent("opus", "claude", "claude-max"),
                    agent("gpt", "codex", "chatgpt-plus"),
                    agent("gem", "agy", "gemini"),
                ],
                cooldown: None,
            });
            tweak(d);
        })
    }

    async fn wait_status(&self, id: &TaskId, status: TaskStatus) -> Task {
        let deadline = Instant::now() + WAIT;
        loop {
            let t = self.store.task(id).await.unwrap();
            if t.status == status {
                return t;
            }
            assert!(
                Instant::now() < deadline,
                "task {id} is {} ({:?}); want {status}",
                t.status,
                t.reason
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn run(&self, prompt: &str) -> RunRequest {
        RunRequest {
            prompt: prompt.into(),
            dir: self.repo.clone(),
            ..RunRequest::default()
        }
    }
}

async fn stop(s: &Service) {
    s.stop(Duration::from_secs(10)).await.unwrap();
}

async fn wait_for(mut cond: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !cond().await {
        assert!(Instant::now() < deadline, "condition not met in time");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Blocks an agent's edit until the file `gate` is there.
fn opened(gate: &Path) -> impl Fn() -> Result<(), String> + Send + 'static {
    let gate = gate.to_path_buf();
    move || {
        let deadline = Instant::now() + WAIT;
        while !gate.exists() {
            if Instant::now() > deadline {
                return Err("the gate never opened".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

fn write_file(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("out.txt"), "x\n").map_err(|e| e.to_string())
}

fn done(events: &[Event]) -> bool {
    events
        .iter()
        .any(|e| e.kind == EventKind::TaskStatus && e.status.as_deref() == Some("done"))
}

#[tokio::test(flavor = "multi_thread")]
async fn run_and_watch() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::editing("done", write_file)]);
    let prompt =
        "Add a file named out.txt\n\nwith one line; this second paragraph is not the title.";
    let t = s.run(e.run(prompt)).await.unwrap();
    let (past, mut sub) = s.watch(&t.id, true).await.unwrap();
    let mut seen = past;
    while !done(&seen) {
        match tokio::time::timeout(WAIT, sub.rx.recv())
            .await
            .expect("no done event")
        {
            Some(ev) => seen.push(ev),
            None => panic!("subscription ended (lagged: {})", sub.lagged()),
        }
    }
    s.unwatch(&sub);
    assert!(
        seen[0].kind == EventKind::TaskStatus && seen[0].message.as_deref() == Some("created"),
        "{:?}",
        seen[0]
    );
    assert!(
        seen.iter().all(|ev| ev.task == t.id),
        "event of another task"
    );
    let d = s.get(&t.id).await.unwrap();
    assert!(
        d.task.status == TaskStatus::Done
            && d.steps[0].title == "Add a file named out.txt"
            && d.attempts.len() == 1,
        "{d:?}"
    );
    // A late viewer replays the same history from the log.
    wait_for(async || !s.get(&t.id).await.unwrap().driving).await;
    let (replayed, late) = s.watch(&t.id, true).await.unwrap();
    s.unwatch(&late);
    assert_eq!(
        replayed.len(),
        seen.len(),
        "replay differs from what the live viewer saw"
    );
    stop(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn run_rejects_bad_requests() {
    let e = env().await;
    let s = e.service();
    assert!(
        matches!(s.run(e.run("  ")).await, Err(Error::Invalid(_))),
        "empty prompt"
    );
    let elsewhere = tempfile::tempdir().unwrap();
    let req = RunRequest {
        prompt: "x".into(),
        dir: elsewhere.path().join("missing"),
        ..RunRequest::default()
    };
    assert!(
        matches!(s.run(req).await, Err(Error::Invalid(_))),
        "no such folder"
    );
    stop(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_stops_the_run() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let t = s.run(e.run("hang")).await.unwrap();
    wait_for(async || e.claude.turns().len() == 1).await;
    let got = s.cancel(&t.id).await.unwrap();
    assert_eq!(got.status, TaskStatus::Cancelled);
    wait_for(async || !s.get(&t.id).await.unwrap().driving).await;
    assert_eq!(e.claude.live(), 0, "agent session still open after cancel");
    assert!(
        matches!(s.cancel(&t.id).await, Err(Error::Invalid(_))),
        "second cancel"
    );
    stop(&s).await;
}

/// Live test 2026-12-07: a step without a verify command is not called "verified" in
/// the report: nothing checked it.
#[tokio::test(flavor = "multi_thread")]
async fn report_does_not_call_an_unchecked_step_verified() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::editing("done", write_file)]);
    let t = s.run(e.run("Add out.txt")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let text = s.report(&t.id).await.unwrap().lines().join("\n");
    assert!(text.contains("done, nothing checked it"), "{text}");
    assert!(!text.contains("— verified"), "{text}");
    stop(&s).await;
}

/// Live test 2026-12-08: the report keeps what the step's agent said at the end, so
/// Chef can relay an answer the user asked for. Escapes go (it reaches terminals), and
/// a long answer is cut to `ANSWER` characters; the text keeps an excerpt.
#[tokio::test(flavor = "multi_thread")]
async fn report_keeps_the_agents_final_answer() {
    use openchef_engine::service::{ANSWER, EXCERPT};
    let e = env().await;
    let s = e.service();
    let said = format!(
        "\u{1b}[31mThe write outside the workspace did not work.\u{1b}[0m\n\n{}",
        "x".repeat(ANSWER)
    );
    e.claude.push([Turn::editing(said, write_file)]);
    let t = s
        .run(e.run("Add out.txt and try a write outside"))
        .await
        .unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let report = s.report(&t.id).await.unwrap();
    let agent = s.get(&t.id).await.unwrap().attempts[0].runs();
    let answer = report.steps[0].answer.as_ref().expect("an answer");
    assert_eq!(answer.agent, agent);
    assert!(
        answer
            .text
            .starts_with("[31mThe write outside the workspace did not work."),
        "{}",
        answer.text
    );
    assert!(!answer.text.contains('\u{1b}'), "escapes dropped");
    assert_eq!(answer.text.chars().count(), ANSWER);
    assert!(answer.text.ends_with('…'));
    let text = report.lines().join("\n");
    assert!(text.contains(&format!("    {agent} said:")), "{text}");
    assert!(text.contains("did not work."), "{text}");
    let shown: usize = text
        .lines()
        .filter(|l| l.starts_with("      x"))
        .map(|l| l.trim().chars().count())
        .sum();
    assert!(shown < EXCERPT, "the text keeps an excerpt: {shown}");
    stop(&s).await;
}

/// #288: once a done task's branch is in the user's checkout, the report says so and
/// no longer suggests `openchef merge`.
#[tokio::test(flavor = "multi_thread")]
async fn report_tells_a_merged_task() {
    use openchef_engine::service::Merge;
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::editing("done", write_file)]);
    let t = s.run(e.run("Add out.txt")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let before = s.report(&t.id).await.unwrap();
    assert!(
        matches!(&before.merge, Some(Merge::Branch { command, .. }) if command.contains("openchef merge")),
        "{:?}",
        before.merge
    );
    let patch = s.diff(&t.id).await.unwrap();
    assert!(patch.contains("+++ b/out.txt"), "{patch}");
    s.merge(&t.id).await.unwrap();
    // #601: the change can still be looked at once it is merged.
    assert_eq!(s.diff(&t.id).await.unwrap(), patch);
    let after = s.report(&t.id).await.unwrap();
    let Some(Merge::Merged { branch, into, .. }) = &after.merge else {
        panic!("not reported as merged: {:?}", after.merge);
    };
    let done = s.get(&t.id).await.unwrap().task;
    assert_eq!(Some(branch), done.branch.as_ref());
    assert_ne!(into.as_str(), "HEAD", "the user is on a branch");
    let text = after.lines().join("\n");
    assert!(text.contains("merged: branch"), "{text}");
    assert!(!text.contains("openchef merge"), "{text}");
    // D-116: taken back, it is a task that can be merged again.
    let (_, back) = s.take_back(&t.id).await.unwrap();
    assert!(
        matches!(back, openchef_engine::service::Merged::FastForward(_)),
        "{back:?}"
    );
    let undone = s.report(&t.id).await.unwrap();
    assert!(
        matches!(&undone.merge, Some(Merge::Branch { .. })),
        "{:?}",
        undone.merge
    );
    stop(&s).await;
}

/// #575: the task's commits skip the project's hooks; the report and the merge say
/// which ones, so the user runs their checks.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn report_names_the_hooks_that_did_not_run() {
    use std::os::unix::fs::PermissionsExt as _;
    let e = env().await;
    let s = e.service();
    let hook = e.repo.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    e.claude.push([Turn::editing("done", write_file)]);
    let t = s.run(e.run("Add out.txt")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let report = s.report(&t.id).await.unwrap();
    assert_eq!(report.hooks_skipped, ["pre-commit"]);
    let text = report.lines().join("\n");
    assert!(text.contains("git hooks did not run"), "{text}");
    // The hook that would have refused every commit did not stop the merge.
    s.merge(&t.id).await.unwrap();
    let done = s.get(&t.id).await.unwrap().task;
    assert_eq!(s.commit_hooks(&done).await, ["pre-commit"]);
    stop(&s).await;
}

/// Live test 2026-12-08: a task that only answered changes no file; its step commit
/// stays internal, so the report offers no merge and `merge` brings nothing in.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_changed_no_file_offers_no_merge() {
    use openchef_engine::service::{Merge, Merged};
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::completed("There are 3 files.")]);
    let t = s.run(e.run("How many files are there?")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let report = s.report(&t.id).await.unwrap();
    assert_eq!(report.merge, Some(Merge::Nothing));
    let text = report.lines().join("\n");
    assert!(text.contains("changed no file"), "{text}");
    assert!(!text.contains("openchef merge"), "{text}");
    assert_eq!(s.merge(&t.id).await.unwrap().1, Some(Merged::Nothing));
    // #679, D-137: the task says so beside its status, and Chef may say that its goal was
    // not reached.
    let note = |t: openchef_core::Task| t.reason.unwrap_or_default();
    assert_eq!(note(s.get(&t.id).await.unwrap().task), "changed no file");
    let missed = s.goal_missed(&t.id, "it counted only one folder").await;
    let want = "goal not reached: it counted only one folder";
    assert_eq!(note(missed.unwrap()), want);
    let text = s.report(&t.id).await.unwrap().lines().join("\n");
    assert!(text.contains(&format!("done\nresult: {want}")), "{text}");
    e.claude.push([Turn::editing("added", |dir| {
        std::fs::write(dir.join("a.txt"), "x").map_err(|e| e.to_string())
    })]);
    let t = s.run(e.run("Add a.txt")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    assert_eq!(s.get(&t.id).await.unwrap().task.reason, None);
    stop(&s).await;
}

/// #312: the plan events name who edited and approved the plan, and
/// `Service::merged_into` tells Chef a done task the user merged.
#[tokio::test(flavor = "multi_thread")]
async fn plan_events_name_the_actor_and_a_merge_is_known() {
    use openchef_engine::plan::Plan;
    let e = env().await;
    let s = e.service();
    e.claude.push([
        Turn::completed(plan_answer(&[("a", "true")])),
        Turn::editing("done", write_file),
    ]);
    let t = s.pipeline(e.run("edit me"), false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let p = Plan::from_steps("Edited", &s.get(&t.id).await.unwrap().steps);
    s.edit_plan(&t.id, &p).await.unwrap();
    s.edit_plan_by_chef(&t.id, &p).await.unwrap();
    let notes: Vec<String> = events_of(&s, &t.id, EventKind::Notice)
        .await
        .into_iter()
        .filter_map(|ev| ev.message)
        .collect();
    assert!(
        notes.contains(&"plan edited by the user: 1 steps".to_owned())
            && notes.contains(&"plan edited by Chef: 1 steps".to_owned()),
        "{notes:?}"
    );
    s.approve(&t.id).await.unwrap();
    let statuses: Vec<String> = events_of(&s, &t.id, EventKind::TaskStatus)
        .await
        .into_iter()
        .filter_map(|ev| ev.message)
        .collect();
    assert!(
        statuses.contains(&"plan approved by the user".to_owned()),
        "{statuses:?}"
    );
    e.wait_status(&t.id, TaskStatus::Done).await;
    let done = s.get(&t.id).await.unwrap().task;
    assert_eq!(s.merged_into(&done).await, None, "not merged yet");
    s.merge(&t.id).await.unwrap();
    let into = s.merged_into(&done).await;
    assert!(into.as_deref().is_some_and(|b| b != "HEAD"), "{into:?}");
    stop(&s).await;
}

/// D-110, found live: the user opened another branch while a task ran, and its work went
/// there. It lands on the branch it began on, and is known as merged into that one.
#[tokio::test(flavor = "multi_thread")]
async fn work_lands_on_the_branch_it_began_on() {
    use openchef_engine::service::Merged;
    let e = env().await;
    let s = e.service();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&e.repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let began = git(&["branch", "--show-current"]);
    e.claude.push([Turn::editing("done", write_file)]);
    let t = s.run(e.run("Add out.txt")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    git(&["switch", "--quiet", "-c", "elsewhere"]);
    let here = git(&["rev-parse", "HEAD"]);

    let (task, merged) = s.merge(&t.id).await.unwrap();
    assert!(matches!(merged, Some(Merged::FastForward(_))), "{merged:?}");
    assert_eq!(task.base_branch.as_deref(), Some(began.as_str()));
    assert_eq!(git(&["rev-parse", "HEAD"]), here, "the open branch stays");
    assert!(git(&["ls-tree", "--name-only", &began]).contains("out.txt"));
    let done = s.get(&t.id).await.unwrap().task;
    assert_eq!(s.merged_into(&done).await, Some(began));
    stop(&s).await;
}

fn write_other(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("other.txt"), "other\n").map_err(|e| e.to_string())
}

/// D-078: the user's branch gets the commits Chef chose, each holding its steps, with
/// the task's trailer; the step commits stay on the task's branch, and the task still
/// reads as merged. Parts out of order are refused before anything is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_merge_brings_the_commits_chef_chose() {
    use openchef_engine::service::{Merge, MergePart, Merged};
    let e = env().await;
    let s = e.service();
    e.claude.push([
        Turn::completed(plan_answer(&[("first", "true"), ("second", "true")])),
        Turn::editing("done", write_file),
        Turn::editing("done", write_other),
    ]);
    let t = s.pipeline(e.run("build it"), false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    s.approve(&t.id).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let part = |through_step, message: &str| MergePart {
        through_step,
        message: message.into(),
    };
    let wrong = s
        .merge_as(&t.id, &[part(2, "b"), part(1, "a")])
        .await
        .unwrap_err();
    assert!(wrong.to_string().contains("step order"), "{wrong}");
    let (_, merged) = s
        .merge_as(
            &t.id,
            &[
                part(1, "Add out.txt"),
                part(2, "Add other.txt\n\nWhy: test"),
            ],
        )
        .await
        .unwrap();
    assert!(matches!(merged, Some(Merged::FastForward(_))), "{merged:?}");
    let done = s.get(&t.id).await.unwrap().task;
    let base = done.base_commit.clone().unwrap();
    let range = format!("{base}..HEAD");
    let log = std::process::Command::new("git")
        .args([
            "log",
            "--format=%s|%(trailers:key=OpenChef-Task,valueonly)",
            &range,
        ])
        .current_dir(&e.repo)
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&log.stdout);
    let id = t.id.to_string();
    let lines: Vec<&str> = log.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines,
        [format!("Add other.txt|{id}"), format!("Add out.txt|{id}")],
        "{log}"
    );
    assert!(matches!(
        s.report(&t.id).await.unwrap().merge,
        Some(Merge::Merged { .. })
    ));
    assert!(s.merged_into(&done).await.is_some());
    stop(&s).await;
}

/// Found live: a merge conflicted, a second task brought the change in, and the first
/// one's report still told the user to merge it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_another_task_brought_in_is_merged() {
    use openchef_engine::service::{Merge, Merged};
    let e = env().await;
    let s = e.service();
    let edit = |text: &'static str| {
        Turn::editing(text, move |dir: &Path| {
            std::fs::write(dir.join("out.txt"), text).map_err(|e| e.to_string())
        })
    };
    e.claude.push([edit("theirs"), edit("both")]);
    let first = s.run(e.run("first")).await.unwrap();
    e.wait_status(&first.id, TaskStatus::Done).await;
    std::fs::write(e.repo.join("out.txt"), "mine").unwrap();
    git(&e.repo, &["add", "out.txt"]);
    git(&e.repo, &["commit", "-qm", "mine"]);
    let conflict = s.merge(&first.id).await.unwrap().1;
    assert!(
        matches!(conflict, Some(Merged::Conflict(_))),
        "{conflict:?}"
    );

    let second = s.run(e.run("second")).await.unwrap();
    s.combines(&second.id, &first.id).await.unwrap();
    e.wait_status(&second.id, TaskStatus::Done).await;
    let done = s.get(&first.id).await.unwrap().task;
    assert_eq!(
        s.merged_into(&done).await,
        None,
        "the second is not merged yet"
    );
    s.merge(&second.id).await.unwrap();

    let into = s.merged_into(&done).await.unwrap_or_default();
    assert!(into.contains(second.id.as_str()), "{into}");
    let report = s.report(&first.id).await.unwrap();
    assert!(
        matches!(&report.merge, Some(Merge::Merged { with: Some(by), .. }) if *by == second.id),
        "{:?}",
        report.merge
    );
    let again = s.merge(&first.id).await.unwrap_err().to_string();
    assert!(again.contains("already"), "{again}");
    stop(&s).await;
}

/// Found live: `gc` kept the worktree of a task whose change another task brought in
/// after a conflict (D-123), as if its work were not merged.
#[tokio::test(flavor = "multi_thread")]
async fn gc_removes_a_task_another_task_brought_in() {
    use openchef_engine::service::GcOptions;
    use std::sync::atomic::Ordering;
    let mut e = env().await;
    let (ahead, clock) = e.clocked().await;
    let s = e.service_deps(|d| d.engine.now = Some(Arc::clone(&clock)));
    let edit = |text: &'static str| {
        Turn::editing(text, move |dir: &Path| {
            std::fs::write(dir.join("out.txt"), text).map_err(|e| e.to_string())
        })
    };
    e.claude.push([edit("theirs"), edit("both")]);
    let first = s.run(e.run("first")).await.unwrap();
    e.wait_status(&first.id, TaskStatus::Done).await;
    std::fs::write(e.repo.join("out.txt"), "mine").unwrap();
    git(&e.repo, &["add", "out.txt"]);
    git(&e.repo, &["commit", "-qm", "mine"]);
    assert!(
        s.merge(&first.id).await.unwrap().1.is_some(),
        "it conflicts"
    );
    let second = s.run(e.run("second")).await.unwrap();
    s.combines(&second.id, &first.id).await.unwrap();
    e.wait_status(&second.id, TaskStatus::Done).await;
    s.merge(&second.id).await.unwrap();
    let first_wt = e.store.task(&first.id).await.unwrap().worktree.unwrap();
    assert!(first_wt.exists());

    ahead.store(31, Ordering::SeqCst);
    let done = s
        .gc(GcOptions {
            days: 30,
            keep_costs: 20,
            dry_run: false,
        })
        .await
        .unwrap();
    assert!(!first_wt.exists(), "{done:?}");
    assert!(!done.kept.iter().any(|(id, _)| *id == first.id), "{done:?}");
    stop(&s).await;
}

/// Writes `out.txt` and leaves build output beside it, as a build in the worktree does.
fn built(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir.join("target/debug")).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("target/debug/big.o"), "x").map_err(|e| e.to_string())?;
    std::fs::write(dir.join(".gitignore"), "target/\n").map_err(|e| e.to_string())?;
    write_file(dir)
}

/// Seen live: six finished tasks of a Rust project held 41 GB of build output after four
/// hours. Merged work loses it at once, other finished tasks after a day; the rest of
/// the worktree stays. With `[retention] days = 0` everything does.
#[tokio::test(flavor = "multi_thread")]
async fn finished_tasks_lose_their_build_output() {
    use openchef_engine::service::GcOptions;
    use std::sync::atomic::Ordering;
    let mut e = env().await;
    let (ahead, clock) = e.clocked().await;
    let s = e.service_deps(|d| d.engine.now = Some(Arc::clone(&clock)));
    let done = async |s: &Service| {
        e.claude.push([Turn::editing("done", built)]);
        let t = s.run(e.run("Add out.txt")).await.unwrap();
        e.wait_status(&t.id, TaskStatus::Done).await;
        (
            t.id.clone(),
            e.store.task(&t.id).await.unwrap().worktree.unwrap(),
        )
    };
    let (_open, open_wt) = done(&s).await;
    let (merged, merged_wt) = done(&s).await;
    assert!(merged_wt.join("target").exists());
    s.merge(&merged).await.unwrap();
    wait_for(async || !merged_wt.join("target").exists()).await;
    assert!(merged_wt.join("out.txt").exists());

    let gc = |dry_run| {
        s.gc(GcOptions {
            days: 30,
            keep_costs: 20,
            dry_run,
        })
    };
    assert!(gc(false).await.unwrap().removed.is_empty(), "not a day old");
    ahead.store(2, Ordering::SeqCst);
    assert_eq!(gc(true).await.unwrap().removed, [open_wt.join("target")]);
    assert!(open_wt.join("target").exists(), "a dry run removed");
    gc(false).await.unwrap();
    assert!(!open_wt.join("target").exists() && open_wt.join("out.txt").exists());
    stop(&s).await;
}

/// Work a deferred turn added after the task that resolved its conflict had begun is in
/// no later resolution either: it is not merged, and `gc` keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn late_work_is_not_merged_by_the_resolution_of_a_resolution() {
    use openchef_engine::service::GcOptions;
    use std::sync::atomic::Ordering;
    let mut e = env().await;
    let (ahead, clock) = e.clocked().await;
    let s = e.service_deps(|d| d.engine.now = Some(Arc::clone(&clock)));
    let edit = |text: &'static str| {
        Turn::editing(text, move |dir: &Path| {
            std::fs::write(dir.join("out.txt"), text).map_err(|e| e.to_string())
        })
    };
    let mine = |text: &str| {
        std::fs::write(e.repo.join("out.txt"), text).unwrap();
        git(&e.repo, &["add", "out.txt"]);
        git(&e.repo, &["commit", "-qm", text]);
    };
    e.claude.push([edit("theirs"), edit("both"), edit("all")]);
    let first = s.run(e.run("first")).await.unwrap();
    e.wait_status(&first.id, TaskStatus::Done).await;
    mine("mine");
    let second = s.run(e.run("second")).await.unwrap();
    s.combines(&second.id, &first.id).await.unwrap();
    e.wait_status(&second.id, TaskStatus::Done).await;
    mine("mine again");

    // A day later the first task's deferred turn commits, the day after that the
    // resolution of the second begins.
    let first_wt = e.store.task(&first.id).await.unwrap().worktree.unwrap();
    std::fs::write(first_wt.join("late.txt"), "late\n").unwrap();
    git(&first_wt, &["add", "late.txt"]);
    let day = OffsetDateTime::now_utc().unix_timestamp() + 86_400;
    let made = std::process::Command::new("git")
        .arg("-C")
        .arg(&first_wt)
        .args(["commit", "-qm", "late"])
        .env("GIT_COMMITTER_DATE", format!("{day} +0000"))
        .status()
        .unwrap();
    assert!(made.success());
    ahead.store(2, Ordering::SeqCst);
    let third = s.run(e.run("third")).await.unwrap();
    s.combines(&third.id, &second.id).await.unwrap();
    e.wait_status(&third.id, TaskStatus::Done).await;
    s.merge(&third.id).await.unwrap();

    let second = s.get(&second.id).await.unwrap().task;
    assert!(s.merged_into(&second).await.is_some(), "the third has it");
    let first = s.get(&first.id).await.unwrap().task;
    assert_eq!(s.merged_into(&first).await, None);
    ahead.store(40, Ordering::SeqCst);
    let done = s
        .gc(GcOptions {
            days: 30,
            keep_costs: 20,
            dry_run: false,
        })
        .await
        .unwrap();
    assert!(first_wt.join("late.txt").exists(), "{done:?}");
    stop(&s).await;
}

/// `gc` removes what a task in a folder too big to track left as well.
#[tokio::test(flavor = "multi_thread")]
async fn gc_removes_the_shadow_of_an_untracked_folder() {
    use openchef_engine::service::GcOptions;
    use std::sync::atomic::Ordering;
    let mut e = env().await;
    let (ahead, clock) = e.clocked().await;
    let (_guard, dir) = folder();
    let home = dir.clone();
    let s = e.service_deps(|d| {
        d.engine.now = Some(Arc::clone(&clock));
        d.engine.user_home = Some(home);
    });
    e.claude.push([Turn::editing("done", write_file)]);
    let t = s
        .run(RunRequest {
            dir,
            ..e.run("Add out.txt")
        })
        .await
        .unwrap();
    assert_eq!(t.workspace, openchef_core::Workspace::Plain);
    e.wait_status(&t.id, TaskStatus::Done).await;
    let shadows = || std::fs::read_dir(e.dir.path().join("shadow")).map_or(0, Iterator::count);
    assert_ne!(shadows(), 0);
    ahead.store(31, Ordering::SeqCst);
    s.gc(GcOptions {
        days: 30,
        keep_costs: 20,
        dry_run: false,
    })
    .await
    .unwrap();
    assert_eq!(shadows(), 0);
    stop(&s).await;
}

/// Records the status events a tap receives.
#[derive(Default)]
struct Statuses(std::sync::Mutex<Vec<(TaskId, String)>>);

impl Sink for Statuses {
    fn publish(&self, ev: Event) {
        if ev.kind == EventKind::TaskStatus
            && let Some(s) = ev.status
        {
            self.0.lock().unwrap().push((ev.task, s));
        }
    }
}

/// #245: the status a cancel sets reaches the tap too, not only the event log, so the
/// daemon's taps (pool slots, the awake hold) see the task end.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_reaches_the_tap() {
    let e = env().await;
    let seen = Arc::new(Statuses::default());
    let tap = Arc::clone(&seen);
    let s = e.service_deps(|d| d.tap = Some(tap));
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let t = s.run(e.run("hang")).await.unwrap();
    wait_for(async || e.claude.turns().len() == 1).await;
    s.cancel(&t.id).await.unwrap();
    assert!(
        seen.0
            .lock()
            .unwrap()
            .contains(&(t.id.clone(), "cancelled".to_owned())),
        "{:?}",
        seen.0.lock().unwrap()
    );
    stop(&s).await;
}

/// Records the kinds of events a tap receives.
#[derive(Default)]
struct Kinds(std::sync::Mutex<Vec<EventKind>>);

impl Sink for Kinds {
    fn publish(&self, ev: Event) {
        self.0.lock().unwrap().push(ev.kind);
    }
}

/// #314: a permission request and its decision reach the daemon's taps, so Chef hears
/// of the requests it must decide (D-046) and of the user's that wait (#172).
#[tokio::test(flavor = "multi_thread")]
async fn requests_reach_the_tap() {
    let e = env().await;
    let seen = Arc::new(Kinds::default());
    let tap = Arc::clone(&seen);
    let s = e.service_deps(|d| d.tap = Some(tap));
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let t = s.run(e.run("hang")).await.unwrap();
    wait_for(async || e.claude.turns().len() == 1).await;
    let res = ask(
        &s,
        chef_request(&t.id, "cargo test"),
        CancellationToken::new(),
    );
    let r = pending_one(&s, &t.id).await;
    s.decide(r.id, ApprovalStatus::Allowed, None).await.unwrap();
    asked(res).await;
    let kinds = seen.0.lock().unwrap().clone();
    assert!(
        kinds.contains(&EventKind::ApprovalRequested)
            && kinds.contains(&EventKind::ApprovalDecided),
        "{kinds:?}"
    );
    s.cancel(&t.id).await.unwrap();
    stop(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_after_attention() {
    let e = env().await;
    let s = e.service();
    e.claude
        .push([Turn::failing(FailureKind::Auth, "token expired")]);
    let t = s.run(e.run("p")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    wait_for(async || !s.get(&t.id).await.unwrap().driving).await;
    e.claude.push([Turn::editing("", write_file)]);
    s.retry(&t.id).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    assert!(
        matches!(s.retry(&t.id).await, Err(Error::Invalid(_))),
        "retry of a done task"
    );
    stop(&s).await;
}

/// A task parked in `waiting_quota` wakes by itself when the quota resets.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_quota_wakes_up() {
    let e = env().await;
    let s = e.service();
    let reset = OffsetDateTime::now_utc() + time::Duration::milliseconds(300);
    let exhausted = || {
        let mut f = Failure::new(FailureKind::QuotaExhausted, "out");
        f.resets_at = Some(reset);
        Turn {
            fail: Some(f),
            ..Turn::default()
        }
    };
    e.claude.push([exhausted()]);
    e.codex.push([exhausted()]);
    e.claude.push([Turn::editing("", write_file)]);
    let t = s.run(e.run("p")).await.unwrap();
    // The wait can be shorter than one poll, so the event log proves the task waited.
    e.wait_status(&t.id, TaskStatus::Done).await;
    let (past, sub) = s.watch(&t.id, true).await.unwrap();
    s.unwatch(&sub);
    let statuses: Vec<String> = past
        .iter()
        .filter(|ev| ev.kind == EventKind::TaskStatus)
        .filter_map(|ev| ev.status.clone())
        .collect();
    assert!(
        statuses.iter().any(|st| st == "waiting_quota"),
        "never waited for quota: {statuses:?}"
    );
    stop(&s).await;
}

/// A daemon restart: the new service kills leftovers and resumes the running task.
#[tokio::test(flavor = "multi_thread")]
async fn start_resumes_after_restart() {
    let e = env().await;
    let first = e.service();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let t = first.run(e.run("p")).await.unwrap();
    wait_for(async || e.claude.turns().len() == 1).await;
    stop(&first).await;
    assert_eq!(
        e.store.task(&t.id).await.unwrap().status,
        TaskStatus::Running,
        "shutdown changed the task"
    );
    e.claude.push([Turn::editing("", write_file)]);
    let second = e.service();
    second.start().await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let turns = e.claude.turns();
    assert!(
        turns
            .last()
            .unwrap()
            .starts_with("The orchestrator restarted"),
        "{turns:?}"
    );
    stop(&second).await;
}

#[test]
fn titles() {
    let long = "ş".repeat(100);
    let got = title(&long);
    assert!(got.chars().count() == 72 && got.ends_with('…'), "{got}");
    assert_eq!(title("  short  \nmore"), "short");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_permission_mode() {
    let e = env().await;
    let default = Arc::new(std::sync::Mutex::new(PermissionMode::AcceptEdits));
    let s = e.service_with(Some({
        let default = Arc::clone(&default);
        Arc::new(move |_: &Path| Ok(*default.lock().unwrap()))
    }));
    e.claude
        .push([Turn::editing("", write_file), Turn::editing("", write_file)]);
    let t = s.run(e.run("p")).await.unwrap();
    assert_eq!(t.permissions, PermissionMode::AcceptEdits, "default");
    e.wait_status(&t.id, TaskStatus::Done).await;
    let bypass = RunRequest {
        permissions: Some(PermissionMode::BypassPermissions),
        ..e.run("p")
    };
    let t = s.run(bypass).await.unwrap();
    assert_eq!(
        t.permissions,
        PermissionMode::BypassPermissions,
        "explicit bypass"
    );
    e.wait_status(&t.id, TaskStatus::Done).await;
    *default.lock().unwrap() = PermissionMode::BypassPermissions;
    assert!(
        matches!(s.run(e.run("p")).await, Err(Error::Invalid(_))),
        "bypass as a default"
    );
    stop(&s).await;
}

// --- the event log (events_test.go) ----------------------------------------------------

fn notice(task: &TaskId, message: &str, step: u32) -> Event {
    let mut ev = Event::new(task, OffsetDateTime::now_utc(), EventKind::Notice);
    ev.message = Some(message.into());
    ev.step = Some(step);
    ev
}

/// A crash can leave the last line without its newline; the next daemon's first event
/// starts its own line and is still replayed.
#[test]
fn event_log_after_cut_short_line() {
    let dir = tempfile::tempdir().unwrap();
    let log = EventLog::new(
        dir.path().to_path_buf(),
        Arc::new(|e| panic!("event log: {e}")),
    );
    let id: TaskId = "k3m9x2q7ab".parse().unwrap();
    let path = log.path(&id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let first = serde_json::to_string(&notice(&id, "one", 1)).unwrap();
    std::fs::write(&path, format!("{first}\n{{\"task\":\"k3m9")).unwrap();
    log.publish(notice(&id, "two", 2));
    let (past, sub) = log.subscribe(&id, true).unwrap();
    log.unsubscribe(&sub);
    let messages: Vec<_> = past.iter().filter_map(|e| e.message.clone()).collect();
    assert_eq!(messages, ["one", "two"]);
}

/// #206: after a restart a new log takes the old file's length from its size, not by
/// reading it: a viewer before the first new event replays everything there (a line cut
/// short skipped), and one after it sees the new event too, each once.
#[test]
fn event_log_after_restart_replays_by_length() {
    let dir = tempfile::tempdir().unwrap();
    let id: TaskId = "k3m9x2q7ab".parse().unwrap();
    let fail = || -> openchef_engine::service::OnFail { Arc::new(|e| panic!("event log: {e}")) };
    let before = EventLog::new(dir.path().to_path_buf(), fail());
    before.publish(notice(&id, "one", 1));
    before.publish(notice(&id, "two", 2));
    let path = before.path(&id);
    drop(before);
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut f, b"{\"task\":\"k3m").unwrap(); // a crash mid-line
    drop(f);
    let after = EventLog::new(dir.path().to_path_buf(), fail());
    let messages = |log: &EventLog| {
        let (past, sub) = log.subscribe(&id, true).unwrap();
        log.unsubscribe(&sub);
        past.iter()
            .filter_map(|e| e.message.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(messages(&after), ["one", "two"]);
    after.publish(notice(&id, "three", 3));
    assert_eq!(messages(&after), ["one", "two", "three"]);
    let report = after.history(&id, |_| true).unwrap();
    assert_eq!(report.len(), 3);
}

/// Every event reaches a viewer exactly once, by replay or live, while the engine keeps
/// publishing during the subscribe.
#[tokio::test(flavor = "multi_thread")]
async fn subscribe_replay_and_live_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(EventLog::new(
        dir.path().to_path_buf(),
        Arc::new(|e| panic!("event log: {e}")),
    ));
    let id: TaskId = "k3m9x2q7ab".parse().unwrap();
    let total = u32::try_from(SUBSCRIBER_BUFFER - 1).unwrap(); // a late reader must not lag
    let publisher = {
        let (log, id) = (Arc::clone(&log), id.clone());
        std::thread::spawn(move || {
            for i in 0..total {
                log.publish(notice(&id, "n", i));
            }
        })
    };
    std::thread::sleep(Duration::from_millis(1)); // let some events land in the log first
    let (past, mut sub) = log.subscribe(&id, true).unwrap();
    publisher.join().unwrap();
    let mut seen: Vec<u32> = past.iter().filter_map(|e| e.step).collect();
    while seen.len() < total as usize {
        let ev = tokio::time::timeout(Duration::from_secs(5), sub.rx.recv())
            .await
            .expect("events missing")
            .expect("ended");
        seen.push(ev.step.unwrap());
    }
    log.unsubscribe(&sub);
    for (i, step) in seen.iter().enumerate() {
        assert_eq!(*step as usize, i, "missed or duplicated");
    }
}

// --- approvals (approvals_test.go) --------------------------------------------------

/// Starts a task whose agent hangs, so requests can be queued for it.
async fn running_task(e: &Env, s: &Service) -> TaskId {
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let before = e.claude.turns().len();
    let t = s.run(e.run("p")).await.unwrap();
    wait_for(async || e.claude.turns().len() == before + 1).await;
    t.id
}

fn request(task: &TaskId, kind: ApprovalKind, tool: Option<&str>, summary: &str) -> AskRequest {
    AskRequest {
        task: Some(task.clone()),
        conversation: None,
        agent: "opus".into(),
        kind,
        tool: tool.map(str::to_owned),
        summary: summary.into(),
        options: Vec::new(),
        raw: None,
        chef: false,
        undecided: None,
    }
}

type Asked = tokio::task::JoinHandle<Result<Approval, Error>>;

fn ask(s: &Service, req: AskRequest, cancel: CancellationToken) -> Asked {
    let s = s.clone();
    tokio::spawn(async move { s.ask(req, &cancel).await })
}

/// The asker's result; a decided request wakes it at once, never by expiring.
async fn asked(res: Asked) -> Approval {
    tokio::time::timeout(WAIT, res)
        .await
        .expect("the asker missed the decision and waits for the request to expire")
        .unwrap()
        .unwrap()
}

async fn pending_one(s: &Service, id: &TaskId) -> Approval {
    let filter = ApprovalFilter {
        task: Some(id.clone()),
        pending: true,
        deferred: false,
        limit: None,
    };
    let mut got = Vec::new();
    wait_for(async || {
        got = s.approvals(filter.clone()).await.unwrap();
        got.len() == 1
    })
    .await;
    got.remove(0)
}

/// A request routed to Chef, as the approver sends it.
fn chef_request(task: &TaskId, summary: &str) -> AskRequest {
    AskRequest {
        chef: true,
        ..request(task, ApprovalKind::Command, Some("Bash"), summary)
    }
}

/// A service whose user notifications are recorded.
fn noted(e: &Env, chef_window: Duration) -> (Service, Arc<std::sync::Mutex<Vec<String>>>) {
    let notes = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s = {
        let notes = Arc::clone(&notes);
        e.service_deps(move |d| {
            d.chef_window = Some(chef_window);
            d.notify = Some(Arc::new(move |_: &str, body: &str| {
                notes.lock().unwrap().push(body.to_owned());
            }));
        })
    };
    (s, notes)
}

/// D-046: Chef decides a request routed to it, recorded as Chef's; one it leaves past
/// its window goes to the user, and Chef can no longer decide it.
#[tokio::test(flavor = "multi_thread")]
async fn chef_decides_in_time_or_the_user_gets_it() {
    let e = env().await;
    let (s, notes) = noted(&e, Duration::from_secs(1));
    let id = running_task(&e, &s).await;

    let res = ask(
        &s,
        chef_request(&id, "cargo test"),
        CancellationToken::new(),
    );
    let p = pending_one(&s, &id).await;
    assert!(
        p.chef && notes.lock().unwrap().is_empty(),
        "Chef's, not the user's"
    );
    s.decide_as(
        p.id,
        ApprovalStatus::Allowed,
        Some("Chef: tests".into()),
        DecidedBy::Chef,
    )
    .await
    .unwrap();
    let got = asked(res).await;
    assert_eq!(got.decided_by, Some(DecidedBy::Chef));

    let res = ask(
        &s,
        chef_request(&id, "cargo bench"),
        CancellationToken::new(),
    );
    let p = pending_one(&s, &id).await;
    let filter = ApprovalFilter {
        task: Some(id.clone()),
        pending: true,
        deferred: false,
        limit: None,
    };
    wait_for(async || {
        s.approvals(filter.clone())
            .await
            .unwrap()
            .first()
            .is_some_and(|a| !a.chef)
    })
    .await;
    // The handover writes the store, then calls the user.
    wait_for(async || notes.lock().unwrap().len() == 1).await;
    let late = s
        .decide_as(p.id, ApprovalStatus::Allowed, None, DecidedBy::Chef)
        .await;
    assert!(matches!(late, Err(Error::Invalid(_))), "{late:?}");
    s.decide(p.id, ApprovalStatus::Denied, None).await.unwrap();
    assert_eq!(asked(res).await.decided_by, Some(DecidedBy::User));
    stop(&s).await;
}

/// D-046: when Chef cannot work, every request waiting for it goes to the user at once.
#[tokio::test(flavor = "multi_thread")]
async fn chef_off_hands_its_requests_to_the_user_at_once() {
    let e = env().await;
    let (s, notes) = noted(&e, Duration::from_secs(3600));
    let id = running_task(&e, &s).await;
    let res = ask(
        &s,
        chef_request(&id, "cargo test"),
        CancellationToken::new(),
    );
    let p = pending_one(&s, &id).await;
    assert!(p.chef);
    s.release_chef_all();
    wait_for(async || notes.lock().unwrap().len() == 1).await;
    let now = s
        .approvals(ApprovalFilter {
            task: Some(id.clone()),
            pending: true,
            deferred: false,
            limit: None,
        })
        .await
        .unwrap();
    assert!(!now[0].chef, "the user's now");
    s.decide(p.id, ApprovalStatus::Allowed, None).await.unwrap();
    assert_eq!(asked(res).await.decided_by, Some(DecidedBy::User));
    stop(&s).await;
}

/// D-094: while nobody watches, a request Chef leaves undecided past its window, or
/// one it holds when it stops working, is deferred for the user, never called out.
#[tokio::test(flavor = "multi_thread")]
async fn chef_undecided_requests_are_deferred_while_nobody_watches() {
    let e = env().await;
    let (s, notes) = noted(&e, Duration::from_secs(1));
    let id = running_task(&e, &s).await;
    let away = |summary: &str| AskRequest {
        undecided: Some("deferred for the user".into()),
        ..chef_request(&id, summary)
    };

    let got = asked(ask(&s, away("cargo bench"), CancellationToken::new())).await;
    assert_eq!(
        (got.status, got.decided_by, got.answer.as_deref()),
        (
            ApprovalStatus::Deferred,
            Some(DecidedBy::Unattended),
            Some("deferred for the user")
        )
    );

    stop(&s).await;

    let e2 = env().await;
    let (s2, notes2) = noted(&e2, Duration::from_secs(3600));
    let id2 = running_task(&e2, &s2).await;
    let req = AskRequest {
        undecided: Some("deferred for the user".into()),
        ..chef_request(&id2, "cargo doc")
    };
    let res = ask(&s2, req, CancellationToken::new());
    let p = pending_one(&s2, &id2).await;
    assert!(p.chef);
    s2.release_chef_all();
    assert_eq!(asked(res).await.status, ApprovalStatus::Deferred);
    assert!(notes.lock().unwrap().is_empty() && notes2.lock().unwrap().is_empty());
    stop(&s2).await;
}

/// D-068, D-094: what Chef allowed in time and holds for the user is not deferred when
/// Chef's window ends: it runs after the hold.
#[tokio::test(flavor = "multi_thread")]
async fn what_chef_allowed_is_not_deferred_while_it_is_held() {
    let e = env().await;
    let (s, _notes) = noted(&e, Duration::from_secs(1));
    s.set_overrule_window(Arc::new(|_| Duration::from_secs(2)));
    let id = running_task(&e, &s).await;
    let req = AskRequest {
        undecided: Some("deferred for the user".into()),
        ..chef_request(&id, "cargo bench")
    };
    let res = ask(&s, req, CancellationToken::new());
    let p = pending_one(&s, &id).await;
    s.decide_as(p.id, ApprovalStatus::Allowed, None, DecidedBy::Chef)
        .await
        .unwrap();
    let got = asked(res).await;
    assert_eq!(
        (got.status, got.decided_by),
        (ApprovalStatus::Allowed, Some(DecidedBy::Chef))
    );
    stop(&s).await;
}

/// Chef learns that the user decided first, also where Chef's yes would be held.
#[tokio::test(flavor = "multi_thread")]
async fn chef_does_not_hold_what_is_settled() {
    let e = env().await;
    let (s, _notes) = noted(&e, Duration::from_secs(60));
    s.set_overrule_window(Arc::new(|_| Duration::from_secs(60)));
    let id = running_task(&e, &s).await;
    let res = ask(
        &s,
        chef_request(&id, "cargo bench"),
        CancellationToken::new(),
    );
    let p = pending_one(&s, &id).await;
    s.decide(p.id, ApprovalStatus::Denied, None).await.unwrap();
    assert_eq!(asked(res).await.status, ApprovalStatus::Denied);
    let late = s
        .decide_as(p.id, ApprovalStatus::Allowed, None, DecidedBy::Chef)
        .await;
    assert!(
        matches!(
            late,
            Err(Error::Settled {
                status: ApprovalStatus::Denied,
                ..
            })
        ),
        "{late:?}"
    );
    stop(&s).await;
}

/// D-089: Chef's own request belongs to a conversation: the user is told, decides it
/// as a task's, and no task's event log hears of it.
#[tokio::test(flavor = "multi_thread")]
async fn chefs_own_request_waits_for_the_user_on_its_conversation() {
    let e = env().await;
    let notes = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s = {
        let notes = Arc::clone(&notes);
        e.service_deps(move |d| {
            d.notify = Some(Arc::new(move |_: &str, body: &str| {
                notes.lock().unwrap().push(body.to_owned());
            }));
        })
    };
    let (conv, _) = s.user_said(&e.repo, None, "publish it").await.unwrap();
    let req = AskRequest {
        task: None,
        conversation: Some(conv.id),
        agent: "Chef".into(),
        kind: ApprovalKind::Command,
        tool: Some("Bash".into()),
        summary: "cargo publish".into(),
        options: Vec::new(),
        raw: None,
        chef: false,
        undecided: None,
    };
    let res = ask(&s, req, CancellationToken::new());
    let mut pending = Vec::new();
    wait_for(async || {
        pending = s
            .approvals(ApprovalFilter {
                pending: true,
                ..ApprovalFilter::default()
            })
            .await
            .unwrap();
        pending.len() == 1
    })
    .await;
    let p = pending.remove(0);
    assert_eq!((p.task_id.clone(), p.conversation), (None, Some(conv.id)));
    assert!(
        p.about
            .as_deref()
            .is_some_and(|about| about.contains("publish it")
                && about.contains(&*conv.folder.to_string_lossy())),
        "the request names its conversation and project: {:?}",
        p.about
    );
    // The user is told (no task to watch); deciding first would settle it before.
    wait_for(async || {
        notes
            .lock()
            .unwrap()
            .iter()
            .any(|n| n.contains("cargo publish"))
    })
    .await;
    s.decide(p.id, ApprovalStatus::Allowed, None).await.unwrap();
    let got = asked(res).await;
    assert_eq!(got.status, ApprovalStatus::Allowed);
    assert_eq!(got.decided_by, Some(DecidedBy::User));
    stop(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_and_decide() {
    let e = env().await;
    let notes = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s = {
        let notes = Arc::clone(&notes);
        e.service_deps(move |d| {
            d.notify = Some(Arc::new(move |_: &str, body: &str| {
                notes.lock().unwrap().push(body.to_owned());
            }));
        })
    };
    let id = running_task(&e, &s).await;
    let (_, mut sub) = s.watch(&id, false).await.unwrap();

    let res = ask(
        &s,
        request(
            &id,
            ApprovalKind::Command,
            Some("Bash"),
            "go test ./...\nrm -rf build",
        ),
        CancellationToken::new(),
    );
    let p = pending_one(&s, &id).await;
    assert_eq!(
        p.summary, "go test ./...\nrm -rf build",
        "people approve exactly what runs"
    );
    let wrong = s
        .decide(p.id, ApprovalStatus::Answered, Some("x".into()))
        .await;
    assert!(
        matches!(wrong, Err(Error::Invalid(_))),
        "answering a command: {wrong:?}"
    );
    s.decide(p.id, ApprovalStatus::Allowed, None).await.unwrap();
    let got = asked(res).await;
    assert_eq!(got.status, ApprovalStatus::Allowed);
    assert_eq!(got.decided_by, Some(DecidedBy::User));
    let second = s.decide(p.id, ApprovalStatus::Denied, None).await;
    assert!(
        matches!(
            second,
            Err(Error::Settled {
                status: ApprovalStatus::Allowed,
                ..
            })
        ),
        "{second:?}"
    );
    // The viewer saw the request and its decision; it was watched, so no notification.
    let mut kinds = Vec::new();
    while kinds.len() < 2 {
        let ev = tokio::time::timeout(WAIT, sub.rx.recv())
            .await
            .unwrap()
            .unwrap();
        if ev.approval.is_some() {
            kinds.push(ev.kind);
        }
    }
    assert_eq!(
        kinds,
        [EventKind::ApprovalRequested, EventKind::ApprovalDecided]
    );
    s.unwatch(&sub);

    // Unwatched: a question notifies the desktop.
    let mut q = request(&id, ApprovalKind::Question, None, "Which port?");
    q.options = vec!["8080".into()];
    let res = ask(&s, q, CancellationToken::new());
    let p = pending_one(&s, &id).await;
    // Notified while pending: a request settled before that point notifies no one.
    wait_for(async || !notes.lock().unwrap().is_empty()).await;
    s.decide(p.id, ApprovalStatus::Answered, Some("9090".into()))
        .await
        .unwrap();
    assert_eq!(asked(res).await.answer.as_deref(), Some("9090"));
    let sent = notes.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    stop(&s).await;
}

/// A decision made the moment the request is listed (an automatic approver is that
/// fast) still wakes the agent: it does not wait for the request to expire.
#[tokio::test(flavor = "multi_thread")]
async fn instant_decision_wakes_the_asker() {
    let e = env().await;
    let s = e.service_deps(|d| d.approval_timeout = Some(Duration::from_secs(60)));
    let id = running_task(&e, &s).await;
    let filter = ApprovalFilter {
        task: Some(id.clone()),
        pending: true,
        deferred: false,
        limit: None,
    };
    for _ in 0..200 {
        let res = ask(
            &s,
            request(&id, ApprovalKind::Command, Some("Bash"), "make"),
            CancellationToken::new(),
        );
        let p = loop {
            if let Some(p) = s.approvals(filter.clone()).await.unwrap().pop() {
                break p;
            }
            tokio::task::yield_now().await;
        };
        s.decide(p.id, ApprovalStatus::Allowed, None).await.unwrap();
        let got = asked(res).await;
        assert_eq!(got.status, ApprovalStatus::Allowed);
        assert_eq!(got.decided_by, Some(DecidedBy::User));
    }
    stop(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_times_out() {
    let e = env().await;
    let s = e.service_deps(|d| d.approval_timeout = Some(Duration::from_millis(50)));
    let id = running_task(&e, &s).await;
    let a = s
        .ask(
            request(&id, ApprovalKind::Command, Some("Bash"), "make"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(a.status, ApprovalStatus::Expired);
    assert_eq!(a.decided_by, Some(DecidedBy::Timeout));
    stop(&s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_withdrawn_when_agent_stops() {
    let e = env().await;
    let s = e.service();
    let id = running_task(&e, &s).await;
    let cancel = CancellationToken::new();
    let res = ask(
        &s,
        request(
            &id,
            ApprovalKind::Tool,
            Some("WebFetch"),
            "https://example.com",
        ),
        cancel.clone(),
    );
    let pending = pending_one(&s, &id).await;
    cancel.cancel();
    let r = res.await.unwrap();
    assert!(
        matches!(r, Err(Error::Withdrawn(n)) if n == pending.id),
        "{r:?}"
    );
    assert_eq!(
        e.store.approval(pending.id).await.unwrap().status,
        ApprovalStatus::Withdrawn
    );
    stop(&s).await;
}

/// A request still pending when the daemon dies stays listed, settled as expired by the
/// next daemon, which tells the task's viewers.
#[tokio::test(flavor = "multi_thread")]
async fn restart_expires_pending_requests() {
    let e = env().await;
    let first = e.service();
    let id = running_task(&e, &first).await;
    let res = ask(
        &first,
        request(&id, ApprovalKind::Command, Some("Bash"), "make"),
        CancellationToken::new(),
    );
    let p = pending_one(&first, &id).await;
    stop(&first).await;
    let r = res.await.unwrap();
    assert!(
        matches!(r, Err(Error::Stopping)),
        "ask across shutdown: {r:?}"
    );
    assert_eq!(
        e.store.approval(p.id).await.unwrap().status,
        ApprovalStatus::Pending,
        "shutdown settled the request"
    );

    e.claude.push([Turn::editing("", write_file)]);
    let second = e.service();
    let _killed = second.start().await.unwrap();
    let got = second
        .approvals(ApprovalFilter {
            task: Some(id.clone()),
            pending: false,
            deferred: false,
            limit: None,
        })
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].status, ApprovalStatus::Expired);
    assert_eq!(got[0].decided_by, Some(DecidedBy::Daemon));
    let (past, sub) = second.watch(&id, true).await.unwrap();
    second.unwatch(&sub);
    assert!(
        past.iter().any(|ev| ev.kind == EventKind::ApprovalDecided
            && ev.approval.as_ref().is_some_and(|a| a.id == p.id)),
        "the expiry was not logged"
    );
    stop(&second).await;
}

/// A decision unattended mode made.
fn away(status: ApprovalStatus, answer: Option<String>) -> openchef_core::Decision {
    openchef_core::Decision {
        status,
        answer,
        decided_by: DecidedBy::Unattended,
    }
}

/// D-044: what an unattended task settles is recorded without waiting; viewers see it
/// requested, then decided; a deferred request keeps the asking attempt and stays for
/// the user, who may reject it once.
#[tokio::test]
async fn unattended_records_without_waiting() {
    let e = env().await;
    let s = e.service();
    let id = running_task(&e, &s).await;
    let (_, mut sub) = s.watch(&id, false).await.unwrap();
    let allowed = s
        .record(
            request(&id, ApprovalKind::Command, Some("Bash"), "cargo test"),
            away(
                ApprovalStatus::Allowed,
                Some("routine while the user was away".into()),
            ),
        )
        .await
        .unwrap();
    assert_eq!(allowed.status, ApprovalStatus::Allowed);
    let deferred = s
        .record(
            request(&id, ApprovalKind::Command, Some("Bash"), "git push"),
            away(ApprovalStatus::Deferred, Some("critical: network".into())),
        )
        .await
        .unwrap();
    let mut seen = Vec::new();
    wait_for(async || {
        while let Ok(ev) = sub.rx.try_recv() {
            if let Some(a) = &ev.approval {
                seen.push((ev.kind, a.id, a.status));
            }
        }
        seen.len() >= 4
    })
    .await;
    assert_eq!(
        seen,
        [
            (
                EventKind::ApprovalRequested,
                allowed.id,
                ApprovalStatus::Pending
            ),
            (
                EventKind::ApprovalDecided,
                allowed.id,
                ApprovalStatus::Allowed
            ),
            (
                EventKind::ApprovalRequested,
                deferred.id,
                ApprovalStatus::Pending
            ),
            (
                EventKind::ApprovalDecided,
                deferred.id,
                ApprovalStatus::Deferred
            ),
        ]
    );
    s.unwatch(&sub);
    let listed = s
        .approvals(ApprovalFilter {
            task: Some(id.clone()),
            pending: false,
            deferred: true,
            limit: None,
        })
        .await
        .unwrap();
    assert_eq!(
        listed,
        std::slice::from_ref(&deferred),
        "only the deferred one is the user's"
    );
    let rejected = s
        .reject_deferred(deferred.id, Some("not tonight".into()))
        .await
        .unwrap();
    assert_eq!(rejected.status, ApprovalStatus::Rejected);
    assert!(matches!(
        s.reject_deferred(deferred.id, None).await,
        Err(Error::Settled {
            status: ApprovalStatus::Rejected,
            ..
        })
    ));
    assert!(
        matches!(
            s.record(
                request(&id, ApprovalKind::Question, None, "which db?"),
                away(ApprovalStatus::Allowed, None),
            )
            .await,
            Err(Error::Invalid(_))
        ),
        "a question is answered, not allowed"
    );
    stop(&s).await;
}

/// D-044: nobody watches and nothing asks, so bypass needs the OS sandbox.
#[tokio::test]
async fn unattended_bypass_needs_a_sandbox() {
    let e = env().await;
    let s = e.service();
    let mut req = e.run("p");
    req.unattended = true;
    req.permissions = Some(openchef_core::PermissionMode::BypassPermissions);
    let err = s.run(req).await.unwrap_err();
    assert!(err.to_string().contains("needs the sandbox"), "{err}");
    let mut req = e.run("p");
    req.unattended = true;
    e.claude.push([Turn::editing("", write_file)]);
    let t = s.run(req).await.unwrap();
    assert!(t.unattended, "the flag is kept on the task");
    e.wait_status(&t.id, TaskStatus::Done).await;
    stop(&s).await;
}

/// A plan document as a planner answers it (final text).
fn plan_answer(steps: &[(&str, &str)]) -> String {
    let steps: Vec<serde_json::Value> = steps
        .iter()
        .map(|(title, verify)| {
            // `true` is not a command on Windows; no verification keeps the test portable.
            let verify = (*verify != "true").then_some(*verify);
            serde_json::json!({"title": title, "prompt": format!("Do: {title}"), "files": ["out.txt"],
                "verify": verify, "size": "small", "importance": "normal", "reason": "needed"})
        })
        .collect();
    format!(
        "Here is the plan:\n```json\n{}\n```",
        serde_json::json!({"title": "Build it", "steps": steps})
    )
}

/// R5.1: a planner's plan waits for approval, runs every step once approved, and the
/// planner's attempt is recorded at step 0 with the `plan` role.
#[tokio::test(flavor = "multi_thread")]
async fn pipeline_plans_and_runs_after_approval() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::completed(plan_answer(&[
        ("first", "true"),
        ("second", "true"),
    ]))]);
    let t = s.pipeline(e.run("build it"), false).await.unwrap();
    assert_eq!(t.status, TaskStatus::Planning);
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    // The run writes the status, then publishes its event: wait for the event (#270).
    let plan_ready = |ev: &Event| {
        ev.status.as_deref() == Some("awaiting_approval")
            && ev
                .message
                .as_deref()
                .is_some_and(|m| m.contains("Build it (2 steps)"))
    };
    let (past, mut sub) = s.watch(&t.id, true).await.unwrap();
    let mut ready = past.iter().any(plan_ready);
    while !ready {
        let ev = tokio::time::timeout(WAIT, sub.rx.recv())
            .await
            .expect("the plan-ready event")
            .expect("the subscription ended");
        ready = plan_ready(&ev);
    }
    s.unwatch(&sub);
    let d = s.get(&t.id).await.unwrap();
    assert_eq!(
        d.steps.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
        ["first", "second"]
    );
    let planner = &d.attempts[0];
    assert!(
        planner.role == openchef_core::AttemptRole::Plan
            && planner.step_index == 0
            && planner.status == openchef_core::AttemptStatus::Succeeded,
        "{planner:?}"
    );
    let first_turn = e.claude.turns().first().cloned().unwrap_or_default();
    assert!(first_turn.contains("You are the planner") && first_turn.contains("build it"));

    e.claude.push([
        Turn::editing("one", write_file),
        Turn::editing("two", write_pushed),
    ]);
    let _approved = s.approve(&t.id).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let d = s.get(&t.id).await.unwrap();
    assert!(
        d.steps
            .iter()
            .all(|st| st.status == openchef_core::StepStatus::Verified),
        "{d:?}"
    );
    assert!(s.approve(&t.id).await.is_err(), "approving twice");
    stop(&s).await;
}

/// Seen live: the plan had left out the files a step needed, its agent kept to the
/// listed ones and wrote nothing, and the step passed on the old code. The list is the
/// plan's guess, a step that should have changed files is asked once, and one that still
/// changed none says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_planned_step_that_changed_no_file_is_asked_once_and_says_so() {
    let e = env().await;
    let s = e.service();
    e.claude.push([
        Turn::completed(plan_answer(&[("first", "true"), ("second", "true")])),
        Turn::completed("out of scope, I changed nothing"),
        Turn::editing("now it is there", write_file),
        Turn::completed("the first step did it already"),
        Turn::completed("nothing is left to change"),
    ]);
    let t = s.pipeline(e.run("build it"), true).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let turns = e.claude.turns();
    assert_eq!(turns.len(), 5, "each step is asked once: {turns:?}");
    assert!(
        turns[1].contains("The plan expects changes in out.txt")
            && turns[1].contains("change that one too"),
        "{}",
        turns[1]
    );
    for asked in [&turns[2], &turns[4]] {
        assert!(
            asked.starts_with("No file has changed in this step"),
            "{asked}"
        );
    }
    let d = s.get(&t.id).await.unwrap();
    let ends: Vec<_> = d
        .attempts
        .iter()
        .filter(|a| a.role == openchef_core::AttemptRole::Implement)
        .map(|a| a.outcome.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(ends, ["verified", "verified; changed no file"]);
    stop(&s).await;
}

/// #287: a pipeline's `--verify` reaches the planner and runs on the finished work;
/// when it fails (and no audit runs) the task waits for the user instead of being done.
#[tokio::test(flavor = "multi_thread")]
async fn pipeline_runs_the_users_verify_after_the_last_step() {
    let e = env().await;
    let s = e.service();
    for (users, done) in [("exit 0", true), ("exit 1", false)] {
        e.claude
            .push([Turn::completed(plan_answer(&[("only", "true")]))]);
        let t = s
            .pipeline(
                RunRequest {
                    verify: Some(format!("  {users} ")),
                    ..e.run("build it")
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            t.verify.as_deref(),
            Some(users),
            "kept on the task, trimmed"
        );
        e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
        let planner = e.claude.turns().last().cloned().unwrap_or_default();
        assert!(planner.contains(users), "the planner's hint: {planner}");
        e.claude.push([Turn::editing("one", write_file)]);
        s.approve(&t.id).await.unwrap();
        if done {
            e.wait_status(&t.id, TaskStatus::Done).await;
        } else {
            let t = e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
            let reason = t.reason.unwrap_or_default();
            assert!(
                reason.contains("the task's verification `exit 1` fails"),
                "{reason}"
            );
        }
    }
    stop(&s).await;
}

/// An invalid plan gets one repair turn quoting its problems; a second invalid answer
/// parks the task with the raw answer in its log.
#[tokio::test(flavor = "multi_thread")]
async fn pipeline_repairs_once_then_needs_attention() {
    let e = env().await;
    let s = e.service();
    e.claude.push([
        Turn::completed("I think we should start with the parser."),
        Turn::completed(plan_answer(&[("only", "true")])),
    ]);
    let t = s.pipeline(e.run("repairable"), false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let turns = e.claude.turns();
    assert!(turns[1].contains("Your plan is not valid"), "{turns:?}");
    assert!(turns[1].contains("no JSON object"), "{turns:?}");

    e.claude.push([
        Turn::completed("still prose"),
        Turn::completed("prose again"),
    ]);
    let t = s.pipeline(e.run("hopeless"), false).await.unwrap();
    let parked = e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    assert!(
        parked
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("still not valid after a repair turn"),
        "{parked:?}"
    );
    let (past, sub) = s.watch(&t.id, true).await.unwrap();
    s.unwatch(&sub);
    assert!(
        past.iter().any(|ev| ev
            .message
            .as_deref()
            .is_some_and(|m| m.contains("prose again"))),
        "the raw answer is in the log"
    );
    // Retrying a pipeline without a plan plans again.
    e.claude
        .push([Turn::completed(plan_answer(&[("only", "true")]))]);
    let again = s.retry(&t.id).await.unwrap();
    assert_eq!(again.status, TaskStatus::Planning);
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    stop(&s).await;
}

/// An event tap that holds the engine run on the first event of a status until the test
/// lets it go: the store already has the status, the run has not ended yet.
struct HoldAt {
    status: &'static str,
    reached: tokio::sync::mpsc::UnboundedSender<()>,
    release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl Sink for HoldAt {
    fn publish(&self, event: Event) {
        if event.kind != EventKind::TaskStatus || event.status.as_deref() != Some(self.status) {
            return;
        }
        let Some(release) = self.release.lock().unwrap().take() else {
            return;
        };
        let _told = self.reached.send(()); // a test that stopped listening fails anyway
        // Blocks one worker thread; the test runs on the other. A timeout only lets go.
        let _released = release.recv_timeout(WAIT);
    }
}

/// A retry that lands while the run that parked a pipeline is still ending plans again
/// (#269): the ending run drives the task on, as it does for a running task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pipeline_retried_while_its_run_ends_plans_again() {
    let e = env().await;
    let (reached_tx, mut reached) = tokio::sync::mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let hold = HoldAt {
        status: "needs_attention",
        reached: reached_tx,
        release: std::sync::Mutex::new(Some(release_rx)),
    };
    let s = e.service_deps(|d| d.tap = Some(Arc::new(hold)));
    e.claude
        .push([Turn::completed("prose"), Turn::completed("prose again")]);
    let t = s.pipeline(e.run("hopeless"), false).await.unwrap();
    tokio::time::timeout(WAIT, reached.recv())
        .await
        .expect("the pipeline was never parked");
    e.claude
        .push([Turn::completed(plan_answer(&[("only", "true")]))]);
    let again = s.retry(&t.id).await.unwrap();
    assert_eq!(again.status, TaskStatus::Planning);
    release.send(()).unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    stop(&s).await;
}

/// A planner out of quota hands planning to the next pool, like a step does; the task
/// waits for quota only when no pool is left.
#[tokio::test(flavor = "multi_thread")]
async fn planner_out_of_quota_fails_over() {
    let e = env().await;
    let s = e.service();
    e.claude
        .push([Turn::failing(FailureKind::RateLimited, "rate limited")]);
    e.codex
        .push([Turn::completed(plan_answer(&[("only", "true")]))]);
    let t = s.pipeline(e.run("plan elsewhere"), false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let d = s.get(&t.id).await.unwrap();
    let planners: Vec<(String, openchef_core::AttemptStatus)> = d
        .attempts
        .iter()
        .filter(|a| a.role == openchef_core::AttemptRole::Plan)
        .map(|a| (a.agent.clone(), a.status))
        .collect();
    assert_eq!(
        planners,
        [
            ("opus".to_owned(), openchef_core::AttemptStatus::FailedOver),
            ("gpt".to_owned(), openchef_core::AttemptStatus::Succeeded),
        ]
    );
    stop(&s).await;
}

/// A planner that goes silent: Chef moves planning to another agent at once, and
/// without Chef the idle limit does; the task does not wait for the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_silent_planner_is_replaced() {
    use openchef_core::AttemptStatus::{Failed, Interrupted, Succeeded};
    use openchef_engine::Order;
    let hang = || Turn {
        hang: true,
        ..Turn::default()
    };
    for by_chef in [true, false] {
        let e = env().await;
        let s = e.service_deps(|d| {
            if !by_chef {
                d.engine.limits.idle_timeout = Duration::from_secs(2);
            }
        });
        e.claude.push([hang()]);
        e.codex
            .push([Turn::completed(plan_answer(&[("only", "true")]))]);
        let t = s.pipeline(e.run("plan it"), false).await.unwrap();
        if by_chef {
            wait_for(async || e.claude.turns().len() == 1).await;
            let first = s.get(&t.id).await.unwrap().attempts[0].id;
            let refused = s.steer(&t.id, first, Order::Message("hurry".into())).await;
            assert!(refused.is_err(), "a planner only moves");
            let to = s.route_runtime(&t.id, first, "codex").await.unwrap();
            let order = Order::Reassign {
                agent: to,
                reason: "it is silent".into(),
                model: None,
            };
            s.steer(&t.id, first, order).await.unwrap();
        }
        e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
        let d = s.get(&t.id).await.unwrap();
        let planners: Vec<_> = d
            .attempts
            .iter()
            .map(|a| (a.agent.as_str(), a.status))
            .collect();
        let left = if by_chef { Interrupted } else { Failed };
        assert_eq!(planners, [("opus", left), ("gpt", Succeeded)]);
        stop(&s).await;
    }
}

/// A planner that crashes, or whose account lacks the model, is replaced too; with nobody
/// left the task says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_crashed_planner_is_replaced() {
    let e = env().await;
    let s = e.service();
    for kind in [FailureKind::Crashed, FailureKind::NotInPlan] {
        e.claude.push([Turn::failing(kind, "it broke")]);
        e.codex
            .push([Turn::completed(plan_answer(&[("only", "true")]))]);
        let t = s.pipeline(e.run("plan it"), false).await.unwrap();
        e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    }

    for cli in [&e.claude, &e.codex] {
        cli.push([Turn::failing(FailureKind::Crashed, "it broke")]);
    }
    let t = s.pipeline(e.run("plan again"), false).await.unwrap();
    let t = e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    assert!(t.reason.as_deref().unwrap().contains("it broke"), "{t:?}");
    stop(&s).await;
}

/// `plan edit` stores a valid edit and refuses an invalid one; `reject` cancels; `--yes`
/// runs a valid plan without stopping.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::many_single_char_names)] // e, s, t, d, p as in the other tests
async fn plan_edit_reject_and_auto_approve() {
    use openchef_engine::plan::Plan;
    let e = env().await;
    let s = e.service();
    e.claude
        .push([Turn::completed(plan_answer(&[("a", "true")]))]);
    let t = s.pipeline(e.run("edit me"), false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let d = s.get(&t.id).await.unwrap();
    let mut p = Plan::from_steps("Edited", &d.steps);
    p.steps[0].title = "renamed".into();
    p.steps.push(p.steps[0].clone());
    let steps = s.edit_plan(&t.id, &p).await.unwrap();
    assert_eq!(steps.len(), 2);
    assert_eq!(s.get(&t.id).await.unwrap().steps[0].title, "renamed");
    p.steps[0].files = vec!["../escape".into()];
    let err = s.edit_plan(&t.id, &p).await.unwrap_err();
    assert!(err.to_string().contains("not valid"), "{err}");
    let rejected = s.reject(&t.id, Some("too big")).await.unwrap();
    assert_eq!(rejected.status, TaskStatus::Cancelled);
    assert!(
        s.edit_plan(&t.id, &p).await.is_err(),
        "editing a cancelled task"
    );

    e.claude.push([
        Turn::completed(plan_answer(&[("auto", "true")])),
        Turn::editing("done", write_file),
    ]);
    let t = s.pipeline(e.run("auto"), true).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    stop(&s).await;
}

/// A daemon stopped while planning: the next start ends the left planning attempt and
/// plans again in a new conversation (D-037).
#[tokio::test(flavor = "multi_thread")]
async fn planning_restarts_after_a_daemon_restart() {
    let e = env().await;
    let first = e.service();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let t = first.pipeline(e.run("plan me"), false).await.unwrap();
    wait_for(async || e.claude.turns().len() == 1).await;
    stop(&first).await;
    assert_eq!(
        e.store.task(&t.id).await.unwrap().status,
        TaskStatus::Planning
    );
    e.claude
        .push([Turn::completed(plan_answer(&[("one", "true")]))]);
    let second = e.service();
    second.start().await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let attempts = e.store.attempts(&t.id).await.unwrap();
    assert_eq!(attempts.len(), 2, "{attempts:?}");
    assert_eq!(
        attempts[0].status,
        openchef_core::AttemptStatus::Interrupted
    );
    assert_eq!(attempts[1].status, openchef_core::AttemptStatus::Succeeded);
    assert!(
        e.claude.turns()[1].contains("You are the planner"),
        "a fresh planning turn"
    );
    stop(&second).await;
}

/// A reviewer's answer with findings `(id, severity, file)`.
fn review_answer(findings: &[(&str, &str, Option<&str>)]) -> String {
    let f: Vec<serde_json::Value> = findings
        .iter()
        .map(|(id, sev, file)| {
            serde_json::json!({"id": id, "severity": sev, "file": file, "line": null, "contract": null,
                "claim": format!("{id} is wrong"), "evidence": "see the diff", "fix": "change it"})
        })
        .collect();
    serde_json::json!({ "findings": f }).to_string()
}

/// A planned one-step pipeline of `importance`, approved and waiting for its turns. Its
/// verification passes on every OS, so review fixes are re-verified for real.
async fn approved_pipeline(e: &Env, s: &Service, importance: &str) -> TaskId {
    let plan = serde_json::json!({"title": "T", "steps": [{"title": "only", "prompt": "write out.txt",
        "files": ["out.txt"], "verify": "git --version", "size": "small", "importance": importance, "reason": "r"}]});
    e.claude.push([Turn::completed(plan.to_string())]);
    let mut req = e.run("reviewed");
    // The task's importance is the floor of its steps'.
    req.importance = Some(importance.parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    t.id
}

/// #206: a pipeline's verification command, written by the planner, is checked before
/// it runs when no person saw it (Chef approved the plan); a refused one does not run
/// and the task waits for a person. So is a run's command, which Chef writes now that
/// `openchef run` is gone (D-080, #400). The commands of a plan the user approved on
/// screen are not checked (#309).
#[tokio::test(flavor = "multi_thread")]
async fn planner_verification_is_checked_before_it_runs() {
    let e = env().await;
    let checked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s = e.service_deps(|d| {
        let checked = Arc::clone(&checked);
        d.engine.check_verify = Some(Arc::new(
            move |_: &Task, command: &str, _: &CancellationToken| {
                checked.lock().unwrap().push(command.to_owned());
                Box::pin(async { Err("it is not routine".to_owned()) })
            },
        ));
    });
    let id = approved_pipeline(&e, &s, "low").await;
    e.claude.push([Turn::editing("done", write_file)]);
    let _approved = s.approve_by_chef(&id).await.unwrap();
    let t = e.wait_status(&id, TaskStatus::NeedsAttention).await;
    let reason = t.reason.unwrap_or_default();
    assert!(
        reason.contains("did not run") && reason.contains("git --version"),
        "{reason}"
    );
    assert!(
        !reason.contains("  "),
        "one space between words (#303): {reason}"
    );
    assert_eq!(*checked.lock().unwrap(), ["git --version"]);
    assert!(
        events_of(&s, &id, EventKind::VerifyStarted)
            .await
            .is_empty(),
        "the refused command ran"
    );

    let mut req = e.run("from Chef");
    req.verify = Some("git status".into());
    e.claude.push([Turn::editing("done", write_file)]);
    let run = s.run(req).await.unwrap();
    let t = e.wait_status(&run.id, TaskStatus::NeedsAttention).await;
    assert!(
        t.reason.unwrap_or_default().contains("git status"),
        "a run's command is refused like the planner's"
    );
    assert_eq!(*checked.lock().unwrap(), ["git --version", "git status"]);

    let seen = approved_pipeline(&e, &s, "low").await;
    e.claude.push([Turn::editing("done", write_file)]);
    s.approve(&seen).await.unwrap();
    e.wait_status(&seen, TaskStatus::Done).await;
    assert_eq!(
        checked.lock().unwrap().len(),
        2,
        "a command the user approved on screen was checked"
    );
    stop(&s).await;
}

/// #398: an implementer of a plan the user approved on screen gets its step's
/// verification command, so it may run exactly that without asking; the planner and
/// reviewers get none, nor does any session of a plan Chef approved.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_user_approved_plans_implementer_gets_its_check() {
    use openchef_core::AttemptRole;
    let e = env().await;
    let seen = Arc::new(std::sync::Mutex::new(
        Vec::<(AttemptRole, Option<String>)>::new(),
    ));
    let s = e.service_deps(|d| {
        let (inner, seen) = (Arc::clone(&d.engine.spec_for), Arc::clone(&seen));
        d.engine.spec_for = Arc::new(
            move |t: &Task,
                  a: &Agent,
                  role: AttemptRole,
                  granted: Option<&openchef_store::Resume>,
                  approved: Option<&str>| {
                seen.lock()
                    .unwrap()
                    .push((role, approved.map(str::to_owned)));
                inner(t, a, role, granted, approved)
            },
        );
    });
    let by_user = approved_pipeline(&e, &s, "low").await;
    e.claude.push([Turn::editing("done", write_file)]);
    s.approve(&by_user).await.unwrap();
    e.wait_status(&by_user, TaskStatus::Done).await;
    let got = std::mem::take(&mut *seen.lock().unwrap());
    assert!(
        got.iter()
            .any(|(r, c)| *r == AttemptRole::Implement && c.as_deref() == Some("git --version")),
        "{got:?}"
    );
    assert!(
        got.iter()
            .all(|(r, c)| *r == AttemptRole::Implement || c.is_none()),
        "{got:?}"
    );

    let by_chef = approved_pipeline(&e, &s, "low").await;
    e.claude.push([Turn::editing("done", write_file)]);
    s.approve_by_chef(&by_chef).await.unwrap();
    e.wait_status(&by_chef, TaskStatus::Done).await;
    let got = std::mem::take(&mut *seen.lock().unwrap());
    assert!(got.iter().all(|(_, c)| c.is_none()), "{got:?}");
    stop(&s).await;
}

/// R5.2: a blocker from the other provider's reviewer gets one fix turn in the
/// implementer's session, re-verification, then the commit; the finding is fixed and the
/// reviewer's attempt has the `review` role.
#[tokio::test(flavor = "multi_thread")]
async fn review_blocker_is_fixed_before_commit() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("first try", write_file),
        Turn::completed("fixed it\nFIXED F1"),
    ]);
    e.codex.push([Turn::completed(review_answer(&[
        ("F1", "blocker", Some("out.txt")),
        ("F2", "nit", None),
    ]))]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let turns = e.claude.turns();
    assert!(
        turns
            .last()
            .unwrap()
            .contains("A reviewer (gpt, another provider)"),
        "{turns:?}"
    );
    let review_turn = e.codex.turns()[0].clone();
    assert!(
        review_turn.contains("You are the reviewer") && review_turn.contains("out.txt"),
        "{review_turn}"
    );
    let findings = e.store.findings(&id).await.unwrap();
    let status: Vec<(&str, &str)> = findings
        .iter()
        .map(|f| (f.finding.as_str(), f.status.as_str()))
        .collect();
    assert_eq!(status, [("F1", "fixed"), ("F2", "nit")]);
    let reviewer = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.role == openchef_core::AttemptRole::Review)
        .unwrap();
    assert_eq!(
        (reviewer.agent.as_str(), reviewer.status),
        ("gpt", openchef_core::AttemptStatus::Succeeded)
    );
    stop(&s).await;
}

/// A reviewer that cannot start leaves its place to the next provider (a live pipeline
/// once committed a critical step unreviewed).
#[tokio::test(flavor = "multi_thread")]
async fn the_next_provider_reviews_when_one_cannot_start() {
    let e = env().await;
    let s = e.three_providers_with(|d| without_audit(&mut d.engine.debate));
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("first try", write_file),
        Turn::completed("fixed it\nFIXED F1"),
    ]);
    e.codex
        .fail_next_open(openchef_runtime::Error::SessionClosed);
    e.agy.push([Turn::completed(review_answer(&[(
        "F1",
        "blocker",
        Some("out.txt"),
    )]))]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let findings = e.store.findings(&id).await.unwrap();
    assert!(
        findings.len() == 1 && findings[0].status == "fixed",
        "{findings:?}"
    );
    let reviewers: Vec<_> = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.role == openchef_core::AttemptRole::Review)
        .map(|a| (a.agent, a.status))
        .collect();
    assert_eq!(
        reviewers,
        [
            ("gpt".to_owned(), openchef_core::AttemptStatus::Failed),
            ("gem".to_owned(), openchef_core::AttemptStatus::Succeeded)
        ]
    );
    let r = s.report(&id).await.unwrap();
    assert!(r.skipped_reviews.is_empty(), "{r:?}");
    stop(&s).await;
}

/// A rebuttal marks the finding disputed; unlocated blockers and nits cost no turn.
#[tokio::test(flavor = "multi_thread")]
async fn review_rebuttals_and_unlocated_findings() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::completed("REBUT F1: the test covers it"),
    ]);
    e.codex.push([Turn::completed(review_answer(&[(
        "F1",
        "major",
        Some("out.txt"),
    )]))]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let f = e.store.findings(&id).await.unwrap();
    assert_eq!(
        (f[0].status.as_str(), f[0].note.as_deref()),
        ("disputed", Some("the test covers it"))
    );

    let id = approved_pipeline(&e, &s, "normal").await;
    let before = e.claude.turns().len();
    e.claude.push([Turn::editing("done", write_file)]);
    e.codex
        .push([Turn::completed(review_answer(&[("F1", "blocker", None)]))]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(
        e.claude.turns().len(),
        before + 1,
        "an unlocated blocker is a nit: no fix turn"
    );
    assert_eq!(e.store.findings(&id).await.unwrap()[0].status, "nit");
    stop(&s).await;
}

/// Low importance skips review; a reviewer that never answers validly is skipped
/// without blocking the step.
#[tokio::test(flavor = "multi_thread")]
async fn review_depth_and_invalid_reviews() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "low").await;
    e.claude.push([Turn::editing("done", write_file)]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert!(e.codex.turns().is_empty(), "low importance has no review");

    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    e.codex.push([
        Turn::completed("looks fine to me"),
        Turn::completed("really fine"),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let codex = e.codex.turns();
    assert!(
        codex.len() == 2 && codex[1].contains("Your findings are not valid"),
        "{codex:?}"
    );
    let (past, sub) = s.watch(&id, true).await.unwrap();
    s.unwatch(&sub);
    assert!(
        past.iter()
            .any(|ev| ev.kind == EventKind::ReviewFinished
                && ev.status.as_deref() == Some("skipped")),
        "the skipped review is recorded"
    );
    stop(&s).await;
}

/// The last round's fixes have no review left to confirm them: findings the implementer
/// reports fixed are fixed, the others stay open, and the step is committed.
#[tokio::test(flavor = "multi_thread")]
async fn review_round_limit_commits_with_open_findings() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::completed("FIXED F1\nI could not get to F2."),
    ]);
    e.codex.push([Turn::completed(review_answer(&[
        ("F1", "blocker", Some("out.txt")),
        ("F2", "major", Some("out.txt")),
    ]))]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.codex.turns().len(), 1, "normal importance reviews once");
    let status: Vec<(String, String)> = e
        .store
        .findings(&id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.finding, f.status))
        .collect();
    assert_eq!(
        status,
        [
            ("F1".to_owned(), "fixed".to_owned()),
            ("F2".to_owned(), "open".to_owned())
        ]
    );
    stop(&s).await;
}

/// The same when a round is left but cannot run (its budget, quota or reviewer is gone):
/// else the merge would wait for the user over findings that are fixed.
#[tokio::test(flavor = "multi_thread")]
async fn a_skipped_round_takes_the_implementers_word_too() {
    let e = env().await;
    // The critique, the first review and its fix turn; the second round has none left, as
    // the last one is the audit's.
    let s = e.service_deps(|d| d.engine.debate.max_turns_per_task = Some(4));
    let id = high_pipeline(&e, &s).await;
    e.claude.push([
        Turn::editing("done", write_file),
        writing("FIXED F1\nI could not get to F2.", "two"),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[
            ("F1", "blocker", Some("out.txt")),
            ("F2", "major", Some("out.txt")),
        ])),
        Turn::completed(review_answer(&[])),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(
        e.codex.turns().len(),
        3,
        "the critique, a review, the audit"
    );
    let status: Vec<(String, String)> = e
        .store
        .findings(&id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.finding, f.status))
        .collect();
    assert_eq!(
        status,
        [
            ("F1".to_owned(), "fixed".to_owned()),
            ("F2".to_owned(), "open".to_owned())
        ]
    );
    stop(&s).await;
}

/// An agent's edit that writes `text` to `out.txt`, then answers `answer`.
fn writing(answer: &str, text: &'static str) -> Turn {
    Turn::editing(answer, move |dir: &Path| {
        std::fs::write(dir.join("out.txt"), text).map_err(|e| e.to_string())
    })
}

/// A `high` pipeline (two review rounds) whose plan the council let through at once.
async fn high_pipeline(e: &Env, s: &Service) -> TaskId {
    e.codex.push([Turn::completed(council_answer(&[]))]);
    approved_pipeline(e, s, "high").await
}

/// A finding reported again in the next round lives on in that round's row: once it is
/// fixed nothing of it stays open.
#[tokio::test(flavor = "multi_thread")]
async fn a_finding_reported_twice_is_settled_once() {
    let e = env().await;
    let s = e.service_deps(|d| without_audit(&mut d.engine.debate));
    let id = high_pipeline(&e, &s).await;
    let found = || Turn::completed(review_answer(&[("F1", "blocker", Some("out.txt"))]));
    e.claude.push([
        writing("done", "one"),
        writing("I changed something", "two"),
        writing("FIXED F1", "three"),
    ]);
    e.codex.push([found(), found()]);
    s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let f1 = |status: &str| ("F1".to_owned(), status.to_owned());
    assert_eq!(
        statuses(&e, &id, 1).await,
        [f1("dismissed"), f1("fixed")],
        "{:?}",
        e.store.findings(&id).await
    );
    stop(&s).await;
}

/// Reviewers number their findings anew each round, so two disputes can share an id:
/// the arbiter rules on each of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_arbiter_tells_disputes_of_two_rounds_apart() {
    let e = env().await;
    let s = e.three_providers_with(|d| {
        without_audit(&mut d.engine.debate);
        d.engine.debate.max_turns_per_task = Some(7);
    });
    let id = high_pipeline(&e, &s).await;
    e.claude.push([
        writing("done", "one"),
        writing("REBUT F1: it is meant so\nFIXED F2", "two"),
        writing("REBUT F1: that is fine", "three"),
        writing("FIXED R2-F1", "four"),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[
            ("F1", "blocker", Some("out.txt")),
            ("F2", "major", Some("out.txt")),
        ])),
        Turn::completed(review_answer(&[("F1", "major", Some("out.txt"))])),
    ]);
    e.agy.push([Turn::completed(
        serde_json::json!({"verdicts": [
            {"id": "R1-F1", "verdict": "dismiss", "reason": "it is meant so"},
            {"id": "R2-F1", "verdict": "uphold", "reason": "it is not fine"}
        ]})
        .to_string(),
    )]);
    s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.agy.turns().len(), 1, "no repair turn");
    let got = statuses(&e, &id, 1).await;
    let got: Vec<(&str, &str)> = got.iter().map(|(f, s)| (f.as_str(), s.as_str())).collect();
    assert_eq!(got, [("F1", "dismissed"), ("F2", "fixed"), ("F1", "fixed")]);
    stop(&s).await;
}

/// An implementer that ignores the interrupt of its fix turn is stopped for good before
/// its work is verified, reviewed and committed.
#[tokio::test(flavor = "multi_thread")]
async fn a_stuck_fix_turn_ends_before_the_work_is_judged() {
    let e = env().await;
    let s = e.service_deps(|d| {
        without_audit(&mut d.engine.debate);
        d.engine.limits.idle_timeout = Duration::from_millis(200);
        d.engine.limits.stop_wait = Duration::from_millis(200);
    });
    let id = high_pipeline(&e, &s).await;
    e.claude.push([
        writing("done", "one"),
        Turn {
            hang: true,
            ignore_interrupt: true,
            ..Turn::default()
        },
    ]);
    let (claude, open) = (e.claude.clone(), Arc::new(std::sync::Mutex::new(None)));
    let seen = Arc::clone(&open);
    let clean = review_answer(&[]);
    e.codex.push([
        Turn::completed(review_answer(&[("F1", "blocker", Some("out.txt"))])),
        Turn::editing(clean, move |_: &Path| {
            *seen.lock().unwrap() = Some(claude.live());
            Ok(())
        }),
    ]);
    s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(
        *open.lock().unwrap(),
        Some(0),
        "sessions of the implementer"
    );
    stop(&s).await;
}

/// With no agent of another provider the review is skipped, said so, and the step is
/// committed: the implementer's provider never reviews its own step (the audit: D-151).
#[tokio::test(flavor = "multi_thread")]
async fn review_needs_another_provider() {
    let e = env().await;
    let s = e.service_deps(|d| {
        d.engine.router = Arc::new(Ordered {
            agents: vec![Agent {
                name: "opus".into(),
                runtime: "claude".into(),
                model: None,
                pool: "claude-max".into(),
                effort: None,
            }],
            cooldown: None,
        });
    });
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.claude.turns().len(), 2, "planner and implementer only");
    let (past, sub) = s.watch(&id, true).await.unwrap();
    s.unwatch(&sub);
    let skipped = past
        .iter()
        .find(|ev| ev.kind == EventKind::ReviewFinished)
        .unwrap();
    assert_eq!(skipped.status.as_deref(), Some("skipped"));
    assert!(
        skipped
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("outside providers claude"),
        "{skipped:?}"
    );
    // The user is told: a done task nobody reviewed must not look reviewed.
    let r = s.report(&id).await.unwrap();
    let steps: Vec<u32> = r.skipped_reviews.iter().map(|r| r.step).collect();
    assert_eq!(steps, [1], "{r:?}");
    assert!(r.lines().iter().any(|l| l == "Not reviewed"), "{r:?}");
    stop(&s).await;
}

/// A one-step plan document of `importance` titled `title`.
fn plan_doc(importance: &str, title: &str) -> String {
    serde_json::json!({"title": "T", "steps": [{"title": title, "prompt": "write out.txt",
        "files": ["out.txt"], "verify": "git --version", "size": "small", "importance": importance,
        "reason": "r"}]})
    .to_string()
}

/// A critic's answer with findings `(id, severity, contract)`.
fn council_answer(findings: &[(&str, &str, Option<&str>)]) -> String {
    let f: Vec<serde_json::Value> = findings
        .iter()
        .map(|(id, sev, contract)| {
            serde_json::json!({"id": id, "severity": sev, "file": null, "line": null,
                "contract": contract, "claim": format!("{id}: the plan misses it"),
                "evidence": "see the plan", "fix": "add it"})
        })
        .collect();
    serde_json::json!({ "findings": f }).to_string()
}

/// `(finding, status)` of a step's findings in store order.
async fn statuses(e: &Env, id: &TaskId, step: u32) -> Vec<(String, String)> {
    e.store
        .findings(id)
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.step_index == step)
        .map(|f| (f.finding, f.status))
        .collect()
}

/// The kinds and statuses of a task's past events of `kind`.
async fn events_of(s: &Service, id: &TaskId, kind: EventKind) -> Vec<Event> {
    let (past, sub) = s.watch(id, true).await.unwrap();
    s.unwatch(&sub);
    past.into_iter().filter(|ev| ev.kind == kind).collect()
}

/// R5.3: a `high` plan gets one critic of another provider; its blocker makes the
/// planner revise in the same session; the second critique is clean, so the plan
/// awaits approval with the finding fixed.
#[tokio::test(flavor = "multi_thread")]
async fn council_revises_a_high_plan() {
    let e = env().await;
    let s = e.service();
    e.claude.push([
        Turn::completed(plan_doc("high", "first")),
        Turn::completed(plan_doc("high", "revised")),
    ]);
    e.codex.push([
        Turn::completed(council_answer(&[("F1", "blocker", Some("step 1"))])),
        Turn::completed(council_answer(&[])),
    ]);
    let mut req = e.run("plan carefully");
    req.importance = Some("high".parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let claude = e.claude.turns();
    assert!(
        claude.len() == 2
            && claude[1].contains("gpt/F1")
            && claude[1].contains("whole revised plan"),
        "{claude:?}"
    );
    let critic = e.codex.turns();
    assert!(
        critic[1].contains("Your findings of the previous round"),
        "{critic:?}"
    );
    let sessions = e
        .codex
        .calls()
        .iter()
        .filter(|c| c.kind == openchef_fake::CallKind::Open)
        .count();
    assert_eq!(sessions, 1, "the critic keeps its session across rounds");
    let steps = e.store.steps(&t.id).await.unwrap();
    assert_eq!(steps[0].title, "revised", "the revision is the stored plan");
    assert_eq!(
        statuses(&e, &t.id, 0).await,
        [("gpt/F1".to_owned(), "fixed".to_owned())]
    );
    let council = e
        .store
        .attempts(&t.id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.role == openchef_core::AttemptRole::Council)
        .unwrap();
    assert_eq!(
        (council.agent.as_str(), council.step_index, council.status),
        ("gpt", 0, openchef_core::AttemptStatus::Succeeded)
    );
    let done = events_of(&s, &t.id, EventKind::CouncilFinished).await;
    assert_eq!(done.last().unwrap().status.as_deref(), Some("locked"));
    stop(&s).await;
}

/// D-165: majors whose steps the revision changed need no second critique.
#[tokio::test(flavor = "multi_thread")]
async fn a_revision_that_answers_the_majors_is_not_read_again() {
    let e = env().await;
    let s = e.service();
    let revised = plan_doc("high", "first").replace("write out.txt", "write and test out.txt");
    e.claude.push([
        Turn::completed(plan_doc("high", "first")),
        Turn::completed(revised),
    ]);
    let found = council_answer(&[("F1", "major", Some("step 1")), ("F2", "nit", None)]);
    e.codex.push([Turn::completed(found)]);
    let mut req = e.run("plan carefully");
    req.importance = Some("high".parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    assert_eq!(e.codex.turns().len(), 1, "one critique");
    let steps = e.store.steps(&t.id).await.unwrap();
    assert_eq!(steps[0].prompt, "write and test out.txt");
    let of = |id: &str, status: &str| (id.to_owned(), status.to_owned());
    assert_eq!(
        statuses(&e, &t.id, 0).await,
        [of("gpt/F1", "fixed"), of("gpt/F2", "nit")]
    );
    let done = events_of(&s, &t.id, EventKind::CouncilFinished).await;
    assert_eq!(done.last().unwrap().status.as_deref(), Some("locked"));
    stop(&s).await;
}

/// A council finding reported again is settled once too, and does not hold the merge.
#[tokio::test(flavor = "multi_thread")]
async fn a_council_finding_reported_twice_is_settled_once() {
    let e = env().await;
    let s = e.service();
    let plan = |title: &str| Turn::completed(plan_doc("critical", title));
    e.claude
        .push([plan("first"), plan("second"), plan("third")]);
    let found = || Turn::completed(council_answer(&[("F1", "blocker", Some("step 1"))]));
    e.codex
        .push([found(), found(), Turn::completed(council_answer(&[]))]);
    let mut req = e.run("plan carefully");
    req.importance = Some("critical".parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let f1 = |status: &str| ("gpt/F1".to_owned(), status.to_owned());
    assert_eq!(statuses(&e, &t.id, 0).await, [f1("dismissed"), f1("fixed")]);
    stop(&s).await;
}

/// D-101: a council task gets a plan from every CLI, each member ranks both plans
/// with its own marked, and the best-ranked plan (here the second CLI's) is stored and
/// waits for approval; every plan, score and ranking is kept for Chef.
#[tokio::test(flavor = "multi_thread")]
async fn a_council_stores_the_best_ranked_plan_and_keeps_them_all() {
    let e = env().await;
    let s = e.service();
    let ranking = r#"{"ranking": ["B", "A"], "critique": "B checks its work"}"#;
    e.claude.push([
        Turn::completed(plan_doc("normal", "first")),
        Turn::completed(ranking.to_owned()),
    ]);
    e.codex.push([
        Turn::completed(plan_doc("normal", "second")),
        Turn::completed(ranking.to_owned()),
    ]);
    let mut req = e.run("plan it together");
    req.council = true;
    let t = s.pipeline(req, false).await.unwrap();
    assert!(t.council);
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let asked = e.claude.turns();
    assert!(
        asked[1].contains("### Plan A (your own plan)") && asked[1].contains("### Plan B\n"),
        "{asked:?}"
    );
    assert!(e.codex.turns()[1].contains("### Plan B (your own plan)"));
    let steps = e.store.steps(&t.id).await.unwrap();
    assert_eq!(
        steps[0].title, "second",
        "the best-ranked plan is the task's plan"
    );
    let plans = s.council(&t.id).await.unwrap();
    let got: Vec<(&str, &str, u32, bool)> = plans
        .iter()
        .map(|p| (p.label.as_str(), p.agent.as_str(), p.score, p.chosen))
        .collect();
    assert_eq!(got, [("A", "opus", 0, false), ("B", "gpt", 2, true)]);
    assert_eq!(plans[0].critique.as_deref(), Some("B checks its work"));
    let done = events_of(&s, &t.id, EventKind::CouncilFinished).await;
    assert_eq!(done.last().unwrap().status.as_deref(), Some("council"));
    let ended: Vec<_> = e
        .store
        .attempts(&t.id)
        .await
        .unwrap()
        .into_iter()
        .map(|a| (a.role, a.status))
        .collect();
    assert!(
        ended
            .iter()
            .all(|(_, st)| *st == openchef_core::AttemptStatus::Succeeded),
        "{ended:?}"
    );
    stop(&s).await;
}

/// D-101: a member whose plan stays invalid after its repair turn is dropped; with one
/// plan left there is no debate round and that plan waits for approval.
#[tokio::test(flavor = "multi_thread")]
async fn a_council_member_without_a_valid_plan_is_dropped() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::completed(plan_doc("normal", "only"))]);
    e.codex.push([
        Turn::completed("no plan here".to_owned()),
        Turn::completed("still none".to_owned()),
    ]);
    let mut req = e.run("plan it together");
    req.council = true;
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    assert_eq!(e.claude.turns().len(), 1, "no ranking with one plan");
    assert_eq!(e.store.steps(&t.id).await.unwrap()[0].title, "only");
    let plans = s.council(&t.id).await.unwrap();
    assert_eq!(plans.len(), 1);
    assert!(plans[0].chosen && plans[0].ranking.is_none());
    let codex = e
        .store
        .attempts(&t.id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.agent == "gpt")
        .unwrap();
    assert_eq!(codex.status, openchef_core::AttemptStatus::Failed);
    stop(&s).await;
}

/// A `critical` plan gets two critics on two other providers and at most three rounds;
/// what they still report after the last round stays open for approval.
#[tokio::test(flavor = "multi_thread")]
async fn council_round_limit_leaves_findings_for_approval() {
    let e = env().await;
    // 6 critiques and 2 revisions exceed a one-step plan's default budget of 6 turns.
    let s = e.three_providers_with(|d| d.engine.debate.max_turns_per_task = Some(20));
    e.claude.push([
        Turn::completed(plan_doc("critical", "v1")),
        Turn::completed(plan_doc("critical", "v2")),
        Turn::completed(plan_doc("critical", "v3")),
    ]);
    let blocker = || Turn::completed(council_answer(&[("F1", "major", Some("step 1"))]));
    e.codex.push([blocker(), blocker(), blocker()]);
    e.agy.push([
        Turn::completed(council_answer(&[("F1", "nit", None)])),
        Turn::completed(council_answer(&[])),
        Turn::completed(council_answer(&[])),
    ]);
    let mut req = e.run("critical change");
    req.importance = Some("critical".parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    assert_eq!((e.codex.turns().len(), e.agy.turns().len()), (3, 3));
    assert_eq!(
        e.claude.turns().len(),
        3,
        "a plan and two revisions; the last round is not revised"
    );
    assert_eq!(e.store.steps(&t.id).await.unwrap()[0].title, "v3");
    let last: Vec<(String, String)> = e
        .store
        .findings(&t.id)
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.round == 3 && f.status == "open")
        .map(|f| (f.finding, f.severity))
        .collect();
    assert_eq!(last, [("gpt/F1".to_owned(), "major".to_owned())]);
    let done = events_of(&s, &t.id, EventKind::CouncilFinished).await;
    assert_eq!(done.last().unwrap().status.as_deref(), Some("findings"));
    stop(&s).await;
}

/// A critic that never answers validly is dropped, and a revision that stays invalid
/// keeps the last valid plan: the council never blocks approval.
#[tokio::test(flavor = "multi_thread")]
async fn council_failures_never_block_approval() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::completed(plan_doc("high", "kept"))]);
    e.codex
        .push([Turn::completed("fine"), Turn::completed("still fine")]);
    let mut req = e.run("p");
    req.importance = Some("high".parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let done = events_of(&s, &t.id, EventKind::CouncilFinished).await;
    assert_eq!(done.last().unwrap().status.as_deref(), Some("skipped"));

    e.claude.push([
        Turn::completed(plan_doc("high", "kept")),
        Turn::completed("not a plan"),
        Turn::completed("still not a plan"),
    ]);
    e.codex.push([Turn::completed(council_answer(&[(
        "F1",
        "blocker",
        Some("step 1"),
    )]))]);
    let mut req = e.run("q");
    req.importance = Some("high".parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    assert_eq!(e.store.steps(&t.id).await.unwrap()[0].title, "kept");
    assert_eq!(
        statuses(&e, &t.id, 0).await,
        [("gpt/F1".to_owned(), "open".to_owned())]
    );
    stop(&s).await;
}

/// R5.3: a rebutted blocker goes to an arbiter on a third pool. Upheld: one fix turn
/// without rebuttals, re-verified, fixed on the FIXED claim. Dismissed: `dismissed`.
#[tokio::test(flavor = "multi_thread")]
async fn arbiter_rules_on_rebuttals() {
    let e = env().await;
    let s = e.three_providers();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::completed("REBUT F1: not a bug\nREBUT F2: covered"),
        Turn::completed("FIXED F1"),
    ]);
    e.codex.push([Turn::completed(review_answer(&[
        ("F1", "blocker", Some("out.txt")),
        ("F2", "major", Some("out.txt")),
    ]))]);
    e.agy.push([Turn::completed(
        serde_json::json!({"verdicts": [
            {"id": "F1", "verdict": "uphold", "reason": "the file is empty"},
            {"id": "F2", "verdict": "dismiss", "reason": "the test covers it"}
        ]})
        .to_string(),
    )]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let fix = e.claude.turns().last().unwrap().clone();
    assert!(
        fix.contains("arbiter (gem) upheld") && fix.contains("can no longer be rebutted"),
        "{fix}"
    );
    let found = e.store.findings(&id).await.unwrap();
    let got: Vec<(&str, &str)> = found
        .iter()
        .map(|f| (f.finding.as_str(), f.status.as_str()))
        .collect();
    assert_eq!(got, [("F1", "fixed"), ("F2", "dismissed")]);
    assert!(
        found[1]
            .note
            .as_deref()
            .unwrap_or_default()
            .contains("arbiter: the test covers it"),
        "{found:?}"
    );
    let arbiter = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.role == openchef_core::AttemptRole::Arbiter)
        .unwrap();
    assert_eq!(
        (arbiter.agent.as_str(), arbiter.pool.as_str()),
        ("gem", "gemini")
    );
    stop(&s).await;
}

/// No third pool leaves rebutted findings disputed, said so; invalid verdicts get one
/// repair turn, then the findings stay disputed too.
#[tokio::test(flavor = "multi_thread")]
async fn arbiter_absent_or_invalid_leaves_disputes() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::completed("REBUT F1: not a bug"),
    ]);
    e.codex.push([Turn::completed(review_answer(&[(
        "F1",
        "blocker",
        Some("out.txt"),
    )]))]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let skipped = events_of(&s, &id, EventKind::ArbitrationFinished).await;
    assert!(
        skipped[0].status.as_deref() == Some("skipped")
            && skipped[0]
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("third pool"),
        "{skipped:?}"
    );
    assert_eq!(
        statuses(&e, &id, 1).await,
        [("F1".to_owned(), "disputed".to_owned())]
    );
    stop(&s).await;

    let s = e.three_providers();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::completed("REBUT F1: not a bug"),
    ]);
    e.codex.push([Turn::completed(review_answer(&[(
        "F1",
        "blocker",
        Some("out.txt"),
    )]))]);
    e.agy
        .push([Turn::completed("uphold"), Turn::completed("I said uphold")]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let agy = e.agy.turns();
    assert!(
        agy.len() == 2 && agy[1].contains("verdicts are not valid"),
        "{agy:?}"
    );
    assert_eq!(
        statuses(&e, &id, 1).await,
        [("F1".to_owned(), "disputed".to_owned())]
    );
    stop(&s).await;
}

// --- circuit breakers (R5.4, D-040) -----------------------------------------------------

/// Points the verification of [`checked_pipeline`] at `done.txt`.
fn check_done(d: &mut Deps) {
    d.engine
        .verify_env
        .push(("OPENCHEF_VERIFY_HELPER".into(), "check:done.txt".into()));
}

fn write_done(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("done.txt"), "done\n").map_err(|e| e.to_string())
}

/// An approved one-step pipeline whose verification fails until `done.txt` exists,
/// always with the same output.
async fn checked_pipeline(e: &Env, s: &Service, importance: &str) -> TaskId {
    let verify = env!("CARGO_BIN_EXE_verify-test-helper");
    assert!(!verify.contains([' ', '"']), "helper path needs quoting");
    let plan = serde_json::json!({"title": "T", "steps": [{"title": "only", "prompt": "create done.txt",
        "files": ["done.txt"], "verify": verify, "size": "small", "importance": importance, "reason": "r"}]});
    e.claude.push([Turn::completed(plan.to_string())]);
    let mut req = e.run("checked");
    req.importance = Some(importance.parse().unwrap());
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    t.id
}

/// An escalation that runs out of quota hands the step on, as any other turn does,
/// instead of stopping the task for the night.
#[tokio::test(flavor = "multi_thread")]
async fn an_escalation_out_of_quota_fails_over() {
    let e = env().await;
    let s = e.three_providers_with(check_done);
    let id = checked_pipeline(&e, &s, "normal").await;
    e.claude
        .push([Turn::completed("tried"), Turn::completed("tried again")]);
    e.codex
        .push([Turn::failing(FailureKind::QuotaExhausted, "out of quota")]);
    // Whoever is next finishes the step; the others may review it.
    e.agy.push([Turn::completed(review_answer(&[]))]);
    e.claude.push([
        Turn::editing("found it", write_done),
        Turn::completed(review_answer(&[])),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let attempts = e.store.attempts(&id).await.unwrap();
    assert!(
        attempts
            .iter()
            .any(|a| a.runtime == "codex" && a.status == openchef_core::AttemptStatus::FailedOver),
        "{attempts:?}"
    );
    stop(&s).await;
}

fn opus_only() -> Arc<Ordered> {
    Arc::new(Ordered {
        agents: vec![Agent {
            name: "opus".into(),
            runtime: "claude".into(),
            model: None,
            pool: "claude-max".into(),
            effort: None,
        }],
        cooldown: None,
    })
}

/// The same verification failure twice stops the implementer; one escalation turn by an
/// agent on another pool finishes the step, with no further review.
#[tokio::test(flavor = "multi_thread")]
async fn stagnant_verification_escalates_to_another_pool() {
    let e = env().await;
    let s = e.three_providers_with(check_done);
    let id = checked_pipeline(&e, &s, "normal").await;
    e.claude
        .push([Turn::completed("tried"), Turn::completed("tried again")]);
    e.codex.push([Turn::editing("found it", write_done)]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(
        e.claude.turns().len(),
        3,
        "plan + two turns, not the third retry"
    );
    let codex = e.codex.turns();
    assert!(
        codex.len() == 1
            && codex[0].contains("taking over this step from another agent (opus)")
            && codex[0].contains("the same verification failure twice in a row")
            && codex[0].contains("missing done.txt"),
        "{codex:?}"
    );
    assert!(e.agy.turns().is_empty(), "the escalation is the last word");
    let attempts: Vec<(String, openchef_core::AttemptStatus)> = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.step_index == 1)
        .map(|a| (a.agent, a.status))
        .collect();
    assert_eq!(
        attempts,
        [
            ("opus".to_owned(), openchef_core::AttemptStatus::Failed),
            ("gpt".to_owned(), openchef_core::AttemptStatus::Succeeded)
        ]
    );
    assert_eq!(events_of(&s, &id, EventKind::Stagnated).await.len(), 1);
    assert_eq!(
        e.store.debate_turns(&id).await.unwrap(),
        1,
        "the escalation"
    );
    stop(&s).await;
}

/// A change the user makes while another agent has taken the step over reaches that
/// agent; it does not end its only turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_request_reaches_the_escalation() {
    let e = env().await;
    let s = e.three_providers_with(check_done);
    let id = checked_pipeline(&e, &s, "normal").await;
    e.claude
        .push([Turn::completed("tried"), Turn::completed("tried again")]);
    e.codex.push([
        Turn {
            hang: true,
            ..Turn::default()
        },
        Turn::editing("found it", write_done),
    ]);
    let _a = s.approve(&id).await.unwrap();
    wait_for(async || e.codex.turns().len() == 1).await;
    assert_eq!(s.change_request(&id, "in blue").await.unwrap(), 1);
    e.wait_status(&id, TaskStatus::Done).await;
    let again = e.codex.turns()[1].clone();
    assert!(
        again.contains("taking over this step from another agent") && again.contains("in blue"),
        "{again}"
    );
    stop(&s).await;
}

/// D-108: a stopped task goes on with Chef's advice, on the agent Chef names; the
/// user's own pin is not Chef's to change.
#[tokio::test(flavor = "multi_thread")]
async fn chef_has_a_stopped_task_tried_again() {
    use openchef_engine::service::Rescue;
    let e = env().await;
    let s = e.service_deps(|d| {
        check_done(d);
        d.engine.router = opus_only();
    });
    let id = checked_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::completed("tried"),
        Turn::completed("tried again"),
        Turn::editing("done now", write_done),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::NeedsAttention).await;
    let advice = || "write done.txt first".to_owned();
    let nobody = s
        .rescue(
            &id,
            Rescue {
                advice: advice(),
                pick: Some(("ghost".into(), None)),
                verify: None,
            },
        )
        .await;
    assert!(nobody.is_err(), "{nobody:?}");
    let _t = s
        .rescue(
            &id,
            Rescue {
                advice: advice(),
                pick: Some(("opus".into(), None)),
                verify: None,
            },
        )
        .await
        .unwrap();
    let t = e.wait_status(&id, TaskStatus::Done).await;
    assert!(
        t.chef_pick && t.agent_pin.as_deref() == Some("opus"),
        "{t:?}"
    );
    let last = e.claude.turns().pop().unwrap();
    assert!(
        last.contains("write done.txt first") && last.contains("stagnated"),
        "{last}"
    );
    stop(&s).await;
}

/// A rescue that is refused changes nothing on the task.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_rescue_leaves_the_task_as_it_was() {
    use openchef_engine::service::Rescue;
    let e = env().await;
    let s = e.service_deps(|d| d.engine.router = opus_only());
    e.claude
        .push([Turn::failing(FailureKind::Protocol, "boom")]);
    let t = s.run(e.run("no check")).await.unwrap();
    let before = e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    let refused = s
        .rescue(
            &t.id,
            Rescue {
                advice: "try again".into(),
                pick: Some(("opus".into(), None)),
                verify: Some("true".into()),
            },
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("did not stop on a check"), "{refused}");
    let after = e.store.task(&t.id).await.unwrap();
    assert_eq!(
        (after.chef_pick, after.agent_pin),
        (before.chef_pick, before.agent_pin)
    );
    stop(&s).await;
}

/// #627: a check that cannot run here is replaced when Chef has the task tried again, on
/// the step and on the task, and the finished work passes with the new one.
#[tokio::test(flavor = "multi_thread")]
async fn chef_replaces_a_check_that_cannot_run() {
    use openchef_engine::service::Rescue;
    let e = env().await;
    let s = e.service_deps(|d| {
        check_done(d);
        d.engine.router = opus_only();
    });
    e.claude.push([
        Turn::editing("done", write_done),
        Turn::completed("the check cannot run"),
        Turn::completed("still cannot run"),
        Turn::completed("nothing to change"),
    ]);
    let wrong = "openchef-no-such-test-tool";
    let mut req = e.run("checked");
    req.verify = Some(wrong.into());
    let t = s.run(req).await.unwrap();
    let stopped = e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    let why = stopped.reason.unwrap_or_default();
    assert!(why.contains("verification"), "{why}");
    let right = env!("CARGO_BIN_EXE_verify-test-helper");
    let rescue = Rescue {
        advice: "the check is fixed".into(),
        pick: None,
        verify: Some(right.into()),
    };
    let _t = s.rescue(&t.id, rescue).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let d = s.get(&t.id).await.unwrap();
    assert_eq!(d.steps[0].verify.as_deref(), Some(right));
    assert_ne!(d.task.verify.as_deref(), Some(wrong));
    stop(&s).await;
}

/// Without another pool a stagnating step needs attention at once.
#[tokio::test(flavor = "multi_thread")]
async fn stagnation_without_escalation_needs_attention() {
    let e = env().await;
    let s = e.service_deps(|d| {
        check_done(d);
        d.engine.router = opus_only();
    });
    let id = checked_pipeline(&e, &s, "normal").await;
    e.claude
        .push([Turn::completed("tried"), Turn::completed("tried again")]);
    let _a = s.approve(&id).await.unwrap();
    let t = e.wait_status(&id, TaskStatus::NeedsAttention).await;
    let reason = t.reason.unwrap_or_default();
    assert!(
        reason.contains("stagnated: the same verification failure")
            && reason.contains("no escalation"),
        "{reason}"
    );
    assert_eq!(e.claude.turns().len(), 3, "plan + two turns");
    stop(&s).await;
}

/// A finding reported again after it was fixed is stagnation too.
#[tokio::test(flavor = "multi_thread")]
async fn reopened_finding_escalates() {
    let e = env().await;
    let s = e.service_deps(|d| {
        d.engine.debate.set_depth(
            openchef_core::Importance::Normal,
            openchef_core::DebateDepth {
                council_critics: 0,
                council_rounds: 0,
                review_rounds: 3,
                audit: false,
            },
        );
    });
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::completed("FIXED F1"),
        Turn::completed("FIXED F2"),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[("F1", "blocker", Some("out.txt"))])),
        Turn::completed(review_answer(&[("F2", "major", Some("out.txt"))])),
        Turn::completed(review_answer(&[("F1", "blocker", Some("out.txt"))])),
        Turn::completed("rewrote it\nFIXED F1"),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let codex = e.codex.turns();
    assert!(
        codex.len() == 4 && codex[3].contains("F1 reported again after a fix"),
        "{codex:?}"
    );
    let open: Vec<(u32, String, String)> = e
        .store
        .findings(&id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.round, f.finding, f.status))
        .collect();
    assert_eq!(
        open,
        [
            (1, "F1".to_owned(), "fixed".to_owned()),
            (2, "F2".to_owned(), "fixed".to_owned()),
            (3, "F1".to_owned(), "fixed".to_owned())
        ]
    );
    stop(&s).await;
}

/// D-166: a reviewer whose session breaks is asked once more in a new session, also when
/// no other provider could review.
#[tokio::test(flavor = "multi_thread")]
async fn a_reviewer_whose_session_breaks_is_asked_again_in_a_new_one() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    e.codex.push([
        Turn::failing(FailureKind::Crashed, "code 404"),
        Turn::completed(review_answer(&[])),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let codex = e.codex.turns();
    assert!(codex.len() == 2 && codex[0] == codex[1], "{codex:?}");
    let opened = e.codex.calls();
    let opened = opened
        .iter()
        .filter(|c| c.kind == openchef_fake::CallKind::Open);
    assert_eq!(opened.count(), 2);
    let done = events_of(&s, &id, EventKind::ReviewFinished).await;
    assert!(
        done.len() == 1 && done[0].status.as_deref() == Some("clean"),
        "{done:?}"
    );
    stop(&s).await;
}

/// A reviewer refused by quota is recorded as skipped for quota; the step commits.
#[tokio::test(flavor = "multi_thread")]
async fn reviewer_out_of_quota_is_skipped_for_quota() {
    let e = env().await;
    let s = e.service_deps(|d| {
        let later = OffsetDateTime::now_utc() + time::Duration::hours(1);
        d.engine.router = Arc::new(Ordered {
            agents: vec![
                Agent {
                    name: "opus".into(),
                    runtime: "claude".into(),
                    model: None,
                    pool: "claude-max".into(),
                    effort: None,
                },
                Agent {
                    name: "gpt".into(),
                    runtime: "codex".into(),
                    model: None,
                    pool: "chatgpt-plus".into(),
                    effort: None,
                },
            ],
            cooldown: Some(Arc::new(move |pool: &str| {
                (pool == "chatgpt-plus").then_some(later)
            })),
        });
    });
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let skipped = events_of(&s, &id, EventKind::ReviewFinished).await;
    assert!(
        skipped.len() == 1
            && skipped[0]
                .message
                .as_deref()
                .unwrap_or_default()
                .starts_with("skipped for quota: "),
        "{skipped:?}"
    );
    assert!(e.codex.turns().is_empty(), "no reviewer turn");
    stop(&s).await;
}

/// A fix turn out of quota fails over like an implement turn; the next attempt's review
/// continues with the next round and the open finding.
#[tokio::test(flavor = "multi_thread")]
async fn fix_turn_out_of_quota_fails_over_and_review_continues() {
    let e = env().await;
    // Only the step's review is under test; the integration audit has its own tests.
    let s = e.service_deps(|d| without_audit(&mut d.engine.debate));
    let id = approved_pipeline(&e, &s, "high").await;
    e.claude.push([
        Turn::editing("done", write_file),
        Turn::failing(FailureKind::QuotaExhausted, "out of quota"),
        Turn::completed(review_answer(&[])),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[("F1", "blocker", Some("out.txt"))])),
        Turn::editing("took over", write_file),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let claude = e.claude.turns();
    assert!(
        claude.len() == 4 && claude[3].contains("round 2") && claude[3].contains("F1"),
        "the second round reviews the handoff with the open finding: {claude:?}"
    );
    let rounds: Vec<(u32, String, String)> = e
        .store
        .findings(&id)
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.round, f.finding, f.status))
        .collect();
    assert_eq!(rounds, [(1, "F1".to_owned(), "fixed".to_owned())]);
    stop(&s).await;
}

/// out.txt and the good.txt it must match. A failover resets the worktree to the last
/// verified state, so the next agent writes both again.
fn write_both(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("good.txt"), "x\n").map_err(|e| e.to_string())?;
    write_file(dir)
}

/// #206: a retry turn of the verification after a review fix that runs out of quota
/// fails over like the fix turn itself, instead of failing the step.
#[tokio::test(flavor = "multi_thread")]
async fn reverify_turn_out_of_quota_fails_over() {
    let e = env().await;
    let s = e.service_deps(|d| without_audit(&mut d.engine.debate));
    // Verification passes while out.txt matches good.txt.
    let plan = serde_json::json!({"title": "T", "steps": [{"title": "only", "prompt": "write out.txt",
        "files": ["out.txt", "good.txt"], "verify": "git diff --no-index --quiet good.txt out.txt",
        "size": "small", "importance": "high", "reason": "r"}]});
    e.claude.push([Turn::completed(plan.to_string())]);
    let mut req = e.run("reviewed");
    req.importance = Some("high".parse().unwrap());
    let id = s.pipeline(req, false).await.unwrap().id;
    e.wait_status(&id, TaskStatus::AwaitingApproval).await;
    let broken =
        |dir: &Path| std::fs::write(dir.join("out.txt"), "broken\n").map_err(|e| e.to_string());
    e.claude.push([
        Turn::editing("done", write_both),
        Turn::editing("fixed F1", broken),
        Turn::failing(FailureKind::QuotaExhausted, "out of quota"),
        Turn::completed(review_answer(&[])),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[("F1", "blocker", Some("out.txt"))])),
        Turn::editing("took over", write_both),
    ]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let attempts = e.store.attempts(&id).await.unwrap();
    assert!(
        attempts
            .iter()
            .any(|a| a.agent == "opus" && a.status == openchef_core::AttemptStatus::FailedOver),
        "{attempts:?}"
    );
    stop(&s).await;
}

/// A used-up budget stops the debate, not the step.
#[tokio::test(flavor = "multi_thread")]
async fn debate_budget_stops_debate_but_not_the_commit() {
    let e = env().await;
    let s = e.service_deps(|d| d.engine.debate.max_turns_per_task = Some(1));
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    e.codex.push([Turn::completed(review_answer(&[(
        "F1",
        "blocker",
        Some("out.txt"),
    )]))]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.claude.turns().len(), 2, "no fix turn after the budget");
    assert_eq!(e.store.findings(&id).await.unwrap()[0].status, "open");
    let notices = events_of(&s, &id, EventKind::Notice).await;
    assert!(
        notices.iter().any(|n| n
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("debate budget used up (1 turns)")),
        "{notices:?}"
    );
    assert_eq!(e.store.debate_turns(&id).await.unwrap(), 1);
    stop(&s).await;
}

/// A router whose `claude-max` pool is under pressure.
struct Pressured(Ordered);

impl openchef_engine::Router for Pressured {
    fn route(
        &self,
        task: &Task,
        step: &openchef_core::Step,
        exclude: &[String],
    ) -> Result<Agent, openchef_engine::NoAgent> {
        self.0.route(task, step, exclude)
    }

    fn agent_named(&self, name: &str) -> Option<Agent> {
        self.0.agent_named(name)
    }

    fn route_independent(
        &self,
        task: &Task,
        step: &openchef_core::Step,
        avoid: &openchef_engine::Avoid,
    ) -> Result<Agent, openchef_engine::NoAgent> {
        self.0.route_independent(task, step, avoid)
    }

    fn pressure(&self, pool: &str) -> Option<String> {
        (pool == "claude-max").then(|| "pool claude-max is yellow".to_owned())
    }
}

/// A router whose reviewers are busy the first `0` times it is asked for one.
struct Busy(std::sync::Mutex<u32>, Ordered, Arc<Marks>);

/// Which attempts were said to be under review, or no longer.
type Marks = std::sync::Mutex<Vec<(i64, bool)>>;

impl openchef_engine::Router for Busy {
    fn route(
        &self,
        task: &Task,
        step: &openchef_core::Step,
        exclude: &[String],
    ) -> Result<Agent, openchef_engine::NoAgent> {
        self.1.route(task, step, exclude)
    }

    fn agent_named(&self, name: &str) -> Option<Agent> {
        self.1.agent_named(name)
    }

    fn under_review(&self, attempt: i64, reviewed: bool) {
        self.2.lock().unwrap().push((attempt, reviewed));
    }

    fn route_independent(
        &self,
        task: &Task,
        step: &openchef_core::Step,
        avoid: &openchef_engine::Avoid,
    ) -> Result<Agent, openchef_engine::NoAgent> {
        assert!(self.2.lock().unwrap().last().is_some_and(|m| m.1));
        let mut left = self.0.lock().unwrap();
        if *left > 0 {
            *left -= 1;
            return Err(openchef_engine::NoAgent {
                resume_at: None,
                reason: "chatgpt-plus is full (2/2 sessions)".into(),
                quota: true,
                busy: true,
            });
        }
        self.1.route_independent(task, step, avoid)
    }
}

/// D-167: a step waits for a reviewer that is only busy, but not for ever.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_waits_for_a_busy_reviewer() {
    for (busy, outcome) in [(3, "clean"), (1000, "skipped")] {
        let marks = Arc::new(Marks::default());
        let e = env().await;
        let s = e.service_deps(|d| {
            let agent = |name: &str, runtime: &str, pool: &str| Agent {
                name: name.into(),
                runtime: runtime.into(),
                model: None,
                pool: pool.into(),
                effort: None,
            };
            let ordered = Ordered {
                agents: vec![
                    agent("opus", "claude", "claude-max"),
                    agent("gpt", "codex", "chatgpt-plus"),
                ],
                cooldown: None,
            };
            d.engine.router = Arc::new(Busy(busy.into(), ordered, Arc::clone(&marks)));
            d.engine.sleep = Some(Arc::new(|_| Box::pin(std::future::ready(()))));
        });
        let id = approved_pipeline(&e, &s, "normal").await;
        e.claude.push([Turn::editing("done", write_file)]);
        e.codex.push([Turn::completed(review_answer(&[]))]);
        let _a = s.approve(&id).await.unwrap();
        e.wait_status(&id, TaskStatus::Done).await;
        let done = events_of(&s, &id, EventKind::ReviewFinished).await;
        assert!(
            done.len() == 1 && done[0].status.as_deref() == Some(outcome),
            "{done:?}"
        );
        let marks = marks.lock().unwrap().clone();
        assert!(
            marks.len() == 2 && marks[0].1 && marks[1] == (marks[0].0, false),
            "{marks:?}"
        );
        stop(&s).await;
    }
}

/// The implementer's pool under pressure lowers a `normal` step's review to none.
#[tokio::test(flavor = "multi_thread")]
async fn pressure_lowers_the_debate() {
    let e = env().await;
    let s = e.service_deps(|d| {
        d.engine.router = Arc::new(Pressured(Ordered {
            agents: vec![
                Agent {
                    name: "opus".into(),
                    runtime: "claude".into(),
                    model: None,
                    pool: "claude-max".into(),
                    effort: None,
                },
                Agent {
                    name: "gpt".into(),
                    runtime: "codex".into(),
                    model: None,
                    pool: "chatgpt-plus".into(),
                    effort: None,
                },
            ],
            cooldown: None,
        }));
    });
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    let _a = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert!(e.codex.turns().is_empty(), "no review at the lowered depth");
    let notices = events_of(&s, &id, EventKind::Notice).await;
    assert!(
        notices.iter().any(|n| n.message.as_deref()
            == Some("debate lowered from normal to low: pool claude-max is yellow")),
        "{notices:?}"
    );
    stop(&s).await;
}

/// Turns the integration audit off for every importance.
fn without_audit(debate: &mut openchef_core::Debate) {
    for i in openchef_core::Importance::ALL {
        let mut d = debate.depth(*i);
        d.audit = false;
        debate.set_depth(*i, d);
    }
}

/// R5.5: a team pipeline with the given `(title, files)` steps, low importance (no
/// review), no verification, awaiting approval.
async fn team_pipeline(e: &Env, s: &Service, steps: &[(&str, &[&str])]) -> TaskId {
    let steps: Vec<serde_json::Value> = steps
        .iter()
        .map(|(title, files)| {
            serde_json::json!({"title": title, "prompt": format!("Do: {title}"), "files": files,
                "size": "small", "importance": "low", "reason": "r"})
        })
        .collect();
    let plan = serde_json::json!({"title": "Team", "steps": steps});
    e.claude.push([Turn::completed(plan.to_string())]);
    let mut req = e.run("team work");
    req.mode = Some(openchef_core::Mode::Team);
    req.importance = Some(openchef_core::Importance::Low);
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    t.id
}

/// The step a team worker's worktree belongs to (`<task>.step-N`).
fn worker_step(dir: &Path) -> u32 {
    let name = dir.file_name().unwrap().to_string_lossy().into_owned();
    name.rsplit_once(".step-")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or_else(|| panic!("not a worker worktree: {name}"))
}

/// The files on a branch of the env's repository.
fn branch_files(e: &Env, branch: &str) -> Vec<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&e.repo)
        .args(["ls-tree", "-r", "--name-only", branch])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn integrations(s: &Service, id: &TaskId) -> Vec<String> {
    events_of(s, id, EventKind::StepIntegrated)
        .await
        .into_iter()
        .map(|ev| ev.status.unwrap_or_default())
        .collect()
}

/// Two steps with disjoint scopes work at the same time, each in its own worktree, and
/// both land on the task's branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn team_runs_disjoint_steps_side_by_side() {
    let e = env().await;
    let s = e.service();
    let id = team_pipeline(&e, &s, &[("a", &["a.txt"]), ("b", &["b.txt"])]).await;
    let arrived = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let together = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let turn = || {
        let (arrived, together) = (Arc::clone(&arrived), Arc::clone(&together));
        Turn::editing("done", move |dir: &Path| {
            use std::sync::atomic::Ordering::SeqCst;
            arrived.fetch_add(1, SeqCst);
            // Both agents are in a turn at once only if the steps run side by side.
            let deadline = Instant::now() + Duration::from_secs(5);
            while arrived.load(SeqCst) < 2 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if arrived.load(SeqCst) >= 2 {
                together.fetch_add(1, SeqCst);
            }
            let n = worker_step(dir);
            std::fs::write(
                dir.join(format!("{}.txt", ["a", "b"][n as usize - 1])),
                "x\n",
            )
            .map_err(|e| e.to_string())
        })
    };
    e.claude.push([turn(), turn()]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(together.load(std::sync::atomic::Ordering::SeqCst), 2);
    let files = branch_files(&e, &format!("openchef/{id}"));
    assert!(
        files.contains(&"a.txt".into()) && files.contains(&"b.txt".into()),
        "{files:?}"
    );
    let d = s.get(&id).await.unwrap();
    assert!(
        d.steps
            .iter()
            .all(|st| st.status == openchef_core::StepStatus::Verified),
        "{d:?}"
    );
    assert_eq!(d.task.mode, openchef_core::Mode::Team);
    assert_eq!(integrations(&s, &id).await, ["integrated", "integrated"]);
    stop(&s).await;
}

/// A step whose scope overlaps an earlier one starts after it is integrated, from the
/// integrated work.
#[tokio::test(flavor = "multi_thread")]
async fn team_runs_overlapping_steps_in_order() {
    let e = env().await;
    let s = e.service();
    let id = team_pipeline(&e, &s, &[("a", &["src"]), ("b", &["src/b.txt"])]).await;
    let saw_first = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::clone(&saw_first);
    e.claude.push([
        Turn::editing("one", |dir: &Path| {
            std::fs::create_dir_all(dir.join("src")).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("src/a.txt"), "a\n").map_err(|e| e.to_string())
        }),
        Turn::editing("two", move |dir: &Path| {
            seen.store(
                worker_step(dir) == 2 && dir.join("src/a.txt").exists(),
                std::sync::atomic::Ordering::SeqCst,
            );
            std::fs::write(dir.join("src/b.txt"), "b\n").map_err(|e| e.to_string())
        }),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert!(
        saw_first.load(std::sync::atomic::Ordering::SeqCst),
        "step 2 started from step 1's integrated work"
    );
    let files = branch_files(&e, &format!("openchef/{id}"));
    assert!(files.contains(&"src/b.txt".into()), "{files:?}");
    stop(&s).await;
}

/// D-150: a step that needs an earlier one's result waits for it, although they share no
/// file: seen in plans, a server names its own file and calls the core of another step.
#[tokio::test(flavor = "multi_thread")]
async fn team_step_waits_for_what_it_builds_on() {
    let e = env().await;
    let s = e.service();
    let step = |title: &str, builds_on: &[u32]| {
        serde_json::json!({"title": title, "prompt": format!("Do: {title}"),
            "files": [format!("{title}.txt")], "builds_on": builds_on,
            "size": "small", "importance": "low", "reason": "r"})
    };
    let plan =
        serde_json::json!({"title": "Team", "steps": [step("core", &[]), step("server", &[1])]});
    e.claude.push([Turn::completed(plan.to_string())]);
    let mut req = e.run("team work");
    req.mode = Some(openchef_core::Mode::Team);
    req.importance = Some(openchef_core::Importance::Low);
    let id = s.pipeline(req, false).await.unwrap().id;
    e.wait_status(&id, TaskStatus::AwaitingApproval).await;
    let steps = s.get(&id).await.unwrap().steps;
    assert_eq!(steps[1].builds_on, [1], "kept with the plan");
    let saw_core = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = Arc::clone(&saw_core);
    e.claude.push([
        Turn::editing("one", |dir: &Path| {
            std::fs::write(dir.join("core.txt"), "a\n").map_err(|e| e.to_string())
        }),
        Turn::editing("two", move |dir: &Path| {
            let there = worker_step(dir) == 2 && dir.join("core.txt").exists();
            seen.store(there, std::sync::atomic::Ordering::SeqCst);
            std::fs::write(dir.join("server.txt"), "b\n").map_err(|e| e.to_string())
        }),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert!(saw_core.load(std::sync::atomic::Ordering::SeqCst));
    stop(&s).await;
}

/// Two steps whose scopes claim to be disjoint edit the same file: the second to
/// finish conflicts, goes back to its agent with the conflict, and the retry lands.
#[tokio::test(flavor = "multi_thread")]
async fn team_conflict_sends_the_step_back() {
    let e = env().await;
    let s = e.service();
    let id = team_pipeline(&e, &s, &[("a", &["a.txt"]), ("b", &["b.txt"])]).await;
    let shared = |dir: &Path| {
        let n = worker_step(dir);
        std::fs::write(dir.join("shared.txt"), format!("from step {n}\n"))
            .map_err(|e| e.to_string())
    };
    e.claude.push([
        Turn::editing("one", shared),
        Turn::editing("two", shared),
        Turn::editing("redone", |dir: &Path| {
            let mut text = std::fs::read_to_string(dir.join("shared.txt")).unwrap_or_default();
            text.push_str("and the other step\n");
            std::fs::write(dir.join("shared.txt"), text).map_err(|e| e.to_string())
        }),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let turns = e.claude.turns();
    let retry = turns.last().unwrap();
    assert!(
        retry.contains("conflicted in: shared.txt") && retry.contains("integration-1.patch"),
        "{retry}"
    );
    assert_eq!(
        integrations(&s, &id).await,
        ["integrated", "conflict", "integrated"]
    );
    let d = s.get(&id).await.unwrap();
    assert!(d.steps.iter().any(|st| st.retries == 1), "{d:?}");
    stop(&s).await;
}

/// A step the queue refused for good starts over when the task is tried again: its agent
/// works on it, the refused commit is not queued once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn team_retry_works_on_the_refused_step_again() {
    let e = env().await;
    let s = e.service_deps(|d| d.engine.limits.max_retries = 0);
    let id = team_pipeline(&e, &s, &[("a", &["a.txt"]), ("b", &["b.txt"])]).await;
    let shared = |dir: &Path| {
        let n = worker_step(dir);
        std::fs::write(dir.join("shared.txt"), format!("from step {n}\n"))
            .map_err(|e| e.to_string())
    };
    e.claude
        .push([Turn::editing("one", shared), Turn::editing("two", shared)]);
    s.approve(&id).await.unwrap();
    let parked = e.wait_status(&id, TaskStatus::NeedsAttention).await;
    assert!(
        parked.reason.as_deref().unwrap_or("").contains("conflicts"),
        "{parked:?}"
    );
    wait_for(async || !s.get(&id).await.unwrap().driving).await;
    let before = e.claude.turns().len();
    e.claude.push([Turn::editing("again", |dir: &Path| {
        let mut text = std::fs::read_to_string(dir.join("shared.txt")).unwrap_or_default();
        text.push_str("and the other step\n");
        std::fs::write(dir.join("shared.txt"), text).map_err(|e| e.to_string())
    })]);
    s.retry(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.claude.turns().len(), before + 1);
    assert_eq!(
        integrations(&s, &id).await,
        ["integrated", "conflict", "integrated"]
    );
    stop(&s).await;
}

/// A failing step does not stop an independent one; its dependent never starts and the
/// task needs attention with the failure.
#[tokio::test(flavor = "multi_thread")]
async fn team_failing_step_leaves_the_others() {
    let e = env().await;
    let s = e.service();
    let id = team_pipeline(
        &e,
        &s,
        &[("a", &["a.txt"]), ("b", &["b.txt"]), ("c", &["a.txt"])],
    )
    .await;
    // Whichever worker gets a turn: step 1 crashes (twice: once more after its resume).
    let turn = || {
        Turn::editing("done", |dir: &Path| match worker_step(dir) {
            1 => Err("step one breaks".into()),
            n => std::fs::write(dir.join(format!("{n}.txt")), "x\n").map_err(|e| e.to_string()),
        })
    };
    e.claude.push([turn(), turn(), turn()]);
    let _approved = s.approve(&id).await.unwrap();
    let parked = e.wait_status(&id, TaskStatus::NeedsAttention).await;
    assert!(
        parked
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("failed twice"),
        "{parked:?}"
    );
    wait_for(async || !s.get(&id).await.unwrap().driving).await;
    let d = s.get(&id).await.unwrap();
    let status: Vec<_> = d.steps.iter().map(|st| st.status).collect();
    assert_eq!(
        status,
        [
            openchef_core::StepStatus::Failed,
            openchef_core::StepStatus::Verified,
            openchef_core::StepStatus::Pending
        ]
    );
    stop(&s).await;
}

/// A daemon restart during team work resumes the unfinished step and does not repeat
/// the integrated one.
#[tokio::test(flavor = "multi_thread")]
async fn team_resumes_after_restart() {
    let e = env().await;
    let first = e.service();
    let id = team_pipeline(&e, &first, &[("a", &["src"]), ("b", &["src/b.txt"])]).await;
    e.claude.push([
        Turn::editing("one", |dir: &Path| {
            std::fs::create_dir_all(dir.join("src")).map_err(|e| e.to_string())?;
            std::fs::write(dir.join("src/a.txt"), "a\n").map_err(|e| e.to_string())
        }),
        Turn {
            hang: true,
            ..Turn::default()
        },
    ]);
    let _approved = first.approve(&id).await.unwrap();
    wait_for(async || e.claude.turns().len() == 3).await;
    stop(&first).await;
    let d = e.store.steps(&id).await.unwrap();
    assert_eq!(d[0].status, openchef_core::StepStatus::Verified);
    e.claude.push([Turn::editing("two", |dir: &Path| {
        std::fs::write(dir.join("src/b.txt"), "b\n").map_err(|e| e.to_string())
    })]);
    let second = e.service();
    second.start().await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let turns = e.claude.turns();
    assert_eq!(
        turns.iter().filter(|t| t.contains("Step 1 of 2")).count(),
        1,
        "step 1 ran once: {turns:?}"
    );
    let files = branch_files(&e, &format!("openchef/{id}"));
    assert!(
        files.contains(&"src/a.txt".into()) && files.contains(&"src/b.txt".into()),
        "{files:?}"
    );
    stop(&second).await;
}

/// Team mode is for pipelines, and never with bypassPermissions.
#[tokio::test(flavor = "multi_thread")]
async fn team_mode_requests_are_checked() {
    let e = env().await;
    let s = e.service();
    let mut run = e.run("solo");
    run.mode = Some(openchef_core::Mode::Team);
    assert!(matches!(s.run(run).await, Err(Error::Invalid(_))));
    let mut bypass = e.run("risky");
    bypass.mode = Some(openchef_core::Mode::Team);
    bypass.permissions = Some(PermissionMode::BypassPermissions);
    assert!(matches!(
        s.pipeline(bypass, false).await,
        Err(Error::Invalid(_))
    ));
    stop(&s).await;
}

/// R5.6: a `high` pipeline of the given `(title, verify)` steps, its plan locked by a
/// clean critic, awaiting approval. Steps write `<title>.txt`.
async fn audited_pipeline(e: &Env, s: &Service, steps: &[(&str, Option<&str>)]) -> TaskId {
    let steps: Vec<serde_json::Value> = steps
        .iter()
        .map(|(title, verify)| {
            serde_json::json!({"title": title, "prompt": format!("write {title}.txt"),
                "files": [format!("{title}.txt")], "verify": verify, "size": "small",
                "importance": "high", "reason": "r"})
        })
        .collect();
    e.claude.push([Turn::completed(
        serde_json::json!({"title": "T", "steps": steps}).to_string(),
    )]);
    e.codex.push([Turn::completed(council_answer(&[]))]);
    let mut req = e.run("audited work");
    req.importance = Some(openchef_core::Importance::High);
    let t = s.pipeline(req, false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    t.id
}

/// Writes `<name>.txt` in the session's directory.
fn writes(name: &'static str) -> Turn {
    Turn::editing("done", move |dir: &Path| {
        std::fs::write(dir.join(format!("{name}.txt")), "x\n").map_err(|e| e.to_string())
    })
}

async fn audit_events(s: &Service, id: &TaskId) -> Vec<(String, String)> {
    events_of(s, id, EventKind::AuditFinished)
        .await
        .into_iter()
        .map(|ev| {
            (
                ev.status.unwrap_or_default(),
                ev.message.unwrap_or_default(),
            )
        })
        .collect()
}

/// The steps' reviews leave the last turn of the budget to the audit (seen live: 3 of 11
/// tasks were merged with no look at the whole, their steps had spent it all).
#[tokio::test(flavor = "multi_thread")]
async fn the_steps_leave_a_debate_turn_for_the_audit() {
    use openchef_core::AttemptRole::{Audit, Review};
    let e = env().await;
    let s = e.service_deps(|d| d.engine.debate.max_turns_per_task = Some(4));
    let id = audited_pipeline(&e, &s, &[("a", None), ("b", None), ("c", None)]).await;
    e.claude.push([writes("a"), writes("b"), writes("c")]);
    e.codex
        .push((0..4).map(|_| Turn::completed(review_answer(&[]))));
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let judged: Vec<_> = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.agent == "gpt" && a.role != openchef_core::AttemptRole::Council)
        .map(|a| (a.role, a.step_index))
        .collect();
    assert_eq!(judged, [(Review, 1), (Review, 2), (Audit, 0)]);
    assert_eq!(e.store.debate_turns(&id).await.unwrap(), 4);
    stop(&s).await;
}

/// D-161: a plain step of audited work gets no review of its own; the audit reads it, and
/// hears that not every step was reviewed.
#[tokio::test(flavor = "multi_thread")]
async fn a_plain_step_of_audited_work_is_left_to_the_audit() {
    use openchef_core::AttemptRole::{Audit, Review};
    let e = env().await;
    let s = e.service();
    let step = |title: &str, importance: &str| {
        serde_json::json!({"title": title, "prompt": format!("write {title}.txt"),
            "files": [format!("{title}.txt")], "size": "small",
            "importance": importance, "reason": "r"})
    };
    let steps = [step("a", "high"), step("b", "normal")];
    e.claude.push([
        Turn::completed(serde_json::json!({"title": "T", "steps": steps}).to_string()),
        writes("a"),
        writes("b"),
    ]);
    e.codex.push([
        Turn::completed(council_answer(&[])),
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[])),
    ]);
    let t = s.pipeline(e.run("audited work"), false).await.unwrap();
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    let _approved = s.approve(&t.id).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let attempts = e.store.attempts(&t.id).await.unwrap();
    let judged: Vec<_> = attempts
        .iter()
        .filter(|a| matches!(a.role, Review | Audit))
        .map(|a| (a.role, a.step_index))
        .collect();
    assert_eq!(judged, [(Review, 1), (Audit, 0)]);
    let audit = e.codex.turns().pop().unwrap();
    assert!(audit.contains("not every step was reviewed"), "{audit}");
    stop(&s).await;
}

/// An auditor without a valid answer leaves its place to the next provider.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_provider_audits_when_one_gives_no_answer() {
    let e = env().await;
    let s = e.three_providers();
    let id = audited_pipeline(&e, &s, &[("a", None)]).await;
    e.claude.push([writes("a")]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn::completed("all good"),
        Turn::completed("really"),
    ]);
    e.agy.push([Turn::completed(review_answer(&[]))]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let auditors: Vec<_> = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.role == openchef_core::AttemptRole::Audit)
        .map(|a| (a.agent, a.status))
        .collect();
    assert_eq!(
        auditors,
        [
            ("gpt".to_owned(), openchef_core::AttemptStatus::Failed),
            ("gem".to_owned(), openchef_core::AttemptStatus::Succeeded)
        ]
    );
    assert_eq!(
        e.store.audit(&id).await.unwrap(),
        Some(openchef_core::Audit::Clean)
    );
    stop(&s).await;
}

/// After the last step of a `high` pipeline, a provider that implemented no step reads
/// the whole diff; a clean audit leaves the task done, its nits reported.
#[tokio::test(flavor = "multi_thread")]
async fn high_pipeline_is_audited_by_an_uninvolved_provider() {
    let e = env().await;
    let s = e.service();
    let id = audited_pipeline(&e, &s, &[("a", Some("git --version")), ("b", None)]).await;
    e.claude.push([writes("a"), writes("b")]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[
            ("F1", "nit", Some("a.txt")),
            ("F2", "nit", None),
        ])),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let audit = e.codex.turns().pop().unwrap();
    assert!(
        audit.contains("integration auditor")
            && audit.contains("+x")
            && audit.contains("1. a (scope: a.txt)")
            && audit.contains("2. b (scope: b.txt)")
            && audit.contains("`git --version`"),
        "{audit}"
    );
    let attempts = e.store.attempts(&id).await.unwrap();
    let auditor = attempts
        .iter()
        .find(|a| a.role == openchef_core::AttemptRole::Audit)
        .unwrap();
    assert_eq!((auditor.runtime.as_str(), auditor.step_index), ("codex", 0));
    assert_eq!(
        e.store.audit(&id).await.unwrap(),
        Some(openchef_core::Audit::Clean)
    );
    let audit_findings: Vec<(String, String)> = e
        .store
        .findings(&id)
        .await
        .unwrap()
        .into_iter()
        .filter(|f| f.phase == "audit")
        .map(|f| (f.finding, f.status))
        .collect();
    assert_eq!(
        audit_findings,
        [("F1".into(), "nit".into()), ("F2".into(), "nit".into())],
        "nits only go to the report"
    );
    assert_eq!(e.store.steps(&id).await.unwrap().len(), 2, "no fix step");
    // The store has `done` before the event is published (#190).
    wait_for(async || done(&events_of(&s, &id, EventKind::TaskStatus).await)).await;
    let statuses: Vec<String> = events_of(&s, &id, EventKind::TaskStatus)
        .await
        .into_iter()
        .filter_map(|ev| ev.status)
        .collect();
    assert!(
        statuses.ends_with(&["reviewing".into(), "done".into()]),
        "{statuses:?}"
    );
    assert_eq!(audit_events(&s, &id).await[0].0, "clean");
    stop(&s).await;
}

/// An audit's blocker and major (D-112) add one fix step, which is not reviewed; after
/// it they are fixed and the task is done without a second audit.
#[tokio::test(flavor = "multi_thread")]
async fn audit_blocker_adds_one_fix_step() {
    let e = env().await;
    let s = e.service();
    let id = audited_pipeline(&e, &s, &[("a", Some("git --version"))]).await;
    e.claude.push([
        writes("a"),
        Turn::editing("fixed", |dir: &Path| {
            std::fs::write(dir.join("a.txt"), "fixed\n").map_err(|e| e.to_string())
        }),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[
            ("F1", "blocker", Some("a.txt")),
            ("F2", "major", Some("a.txt")),
        ])),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let steps = e.store.steps(&id).await.unwrap();
    assert_eq!(steps.len(), 2);
    let fix = &steps[1];
    assert_eq!(fix.title, openchef_engine::audit::FIX_TITLE);
    assert_eq!(fix.files, ["a.txt"]);
    assert_eq!(fix.verify.as_deref(), Some("git --version"));
    assert_eq!(fix.status, openchef_core::StepStatus::Verified);
    let fixer = e.claude.turns().pop().unwrap();
    assert!(
        fixer.contains("F1 [blocker] a.txt: F1 is wrong")
            && fixer.contains("F2 [major] a.txt: F2 is wrong"),
        "{fixer}"
    );
    let open = e.store.findings(&id).await.unwrap();
    assert!(
        open.iter().all(|f| f.status == "fixed"),
        "a fixed finding does not hold the merge up: {open:?}"
    );
    assert_eq!(
        e.codex.turns().len(),
        3,
        "no review of the fix step, no second audit"
    );
    assert_eq!(
        e.store.audit(&id).await.unwrap(),
        Some(openchef_core::Audit::Fixing)
    );
    let events = audit_events(&s, &id).await;
    assert!(
        events.len() == 1 && events[0].0 == "fixing" && events[0].1.contains("go to step 2"),
        "{events:?}"
    );
    let branch = std::process::Command::new("git")
        .arg("-C")
        .arg(&e.repo)
        .args(["show", &format!("openchef/{id}:a.txt")])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&branch.stdout), "fixed\n");
    stop(&s).await;
}

/// Each step passes on its own, but the integrated work fails a step's verification:
/// the failure is a blocker the fix step must make pass.
#[tokio::test(flavor = "multi_thread")]
async fn failing_integrated_verification_is_a_blocker() {
    let e = env().await;
    let s = e.service_deps(|d| {
        d.engine
            .verify_env
            .push(("OPENCHEF_VERIFY_HELPER".into(), "absent:broken.txt".into()));
    });
    let verify = env!("CARGO_BIN_EXE_verify-test-helper");
    assert!(!verify.contains([' ', '"']), "helper path needs quoting");
    let id = audited_pipeline(&e, &s, &[("a", Some(verify)), ("broken", None)]).await;
    e.claude.push([
        writes("a"),
        writes("broken"),
        Turn::editing("removed it", |dir: &Path| {
            std::fs::remove_file(dir.join("broken.txt")).map_err(|e| e.to_string())
        }),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[])),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let fixer = e.claude.turns().pop().unwrap();
    assert!(
        fixer.contains("V1 [blocker] verification") && fixer.contains("unexpected broken.txt"),
        "{fixer}"
    );
    let steps = e.store.steps(&id).await.unwrap();
    assert!(
        steps[2].files.is_empty(),
        "an unlocated blocker leaves the fix unscoped"
    );
    assert_eq!(steps[2].verify.as_deref(), Some(verify));
    stop(&s).await;
}

/// D-151: with one provider, a new session of it audits the work, told that nobody
/// reviewed the step. When that fails too, the audit is skipped and says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_lone_provider_audits_its_work_in_a_new_session() {
    let e = env().await;
    let s = e.service_deps(|d| d.engine.router = opus_only());
    let plan = plan_doc("high", "only");
    let answers = [
        ("clean", vec![Turn::completed(review_answer(&[]))]),
        (
            "skipped",
            [(); 2]
                .map(|()| Turn::failing(FailureKind::Crashed, "it broke"))
                .into(),
        ),
    ];
    for (outcome, audit) in answers {
        e.claude.push([Turn::completed(plan.clone())]);
        let mut req = e.run("alone");
        req.importance = Some(openchef_core::Importance::High);
        let t = s.pipeline(req, false).await.unwrap();
        e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
        e.claude.push([Turn::editing("done", write_file)]);
        e.claude.push(audit);
        let _approved = s.approve(&t.id).await.unwrap();
        e.wait_status(&t.id, TaskStatus::Done).await;
        let events = audit_events(&s, &t.id).await;
        assert!(events.len() == 1 && events[0].0 == outcome, "{events:?}");
        let asked = e.claude.turns().pop().unwrap();
        assert!(asked.contains("not every step was reviewed"), "{asked}");
        let skipped = s.report(&t.id).await.unwrap().skipped_reviews;
        assert_eq!(
            skipped.iter().any(|r| r.step == 0),
            outcome == "skipped",
            "{skipped:?}"
        );
        assert_eq!(
            e.store.audit(&t.id).await.unwrap(),
            Some(openchef_core::Audit::Clean)
        );
    }
    stop(&s).await;
}

/// `normal` pipelines and `run` tasks are not audited.
#[tokio::test(flavor = "multi_thread")]
async fn normal_pipelines_and_runs_are_not_audited() {
    let e = env().await;
    let s = e.service();
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([Turn::editing("done", write_file)]);
    e.codex.push([Turn::completed(review_answer(&[]))]);
    let _approved = s.approve(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.store.audit(&id).await.unwrap(), None);
    assert_eq!(audit_events(&s, &id).await, Vec::new());
    e.claude.push([Turn::editing("done", write_file)]);
    let mut run = e.run("single");
    run.importance = Some(openchef_core::Importance::Critical);
    let t = s.run(run).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    assert_eq!(e.store.audit(&t.id).await.unwrap(), None);
    stop(&s).await;
}

/// A daemon stopped during the audit's review audits again on restart, once.
#[tokio::test(flavor = "multi_thread")]
async fn audit_resumes_after_restart() {
    let e = env().await;
    let first = e.service();
    let id = audited_pipeline(&e, &first, &[("a", None)]).await;
    e.claude.push([writes("a")]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn {
            hang: true,
            ..Turn::default()
        },
    ]);
    let _approved = first.approve(&id).await.unwrap();
    wait_for(async || e.codex.turns().len() == 3).await;
    stop(&first).await;
    assert_eq!(
        e.store.task(&id).await.unwrap().status,
        TaskStatus::Reviewing
    );
    e.codex.push([Turn::completed(review_answer(&[]))]);
    let second = e.service();
    second.start().await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let audits: Vec<openchef_core::AttemptStatus> = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| a.role == openchef_core::AttemptRole::Audit)
        .map(|a| a.status)
        .collect();
    assert_eq!(
        audits,
        [
            openchef_core::AttemptStatus::Interrupted,
            openchef_core::AttemptStatus::Succeeded
        ]
    );
    assert_eq!(e.codex.turns().len(), 4);
    stop(&second).await;
}

/// A daemon stopped after the audit's findings were stored but before its attempt ended
/// takes them up: no second audit, and never a clean one.
#[tokio::test(flavor = "multi_thread")]
async fn stored_audit_findings_survive_a_restart() {
    let e = env().await;
    let first = e.service();
    let id = audited_pipeline(&e, &first, &[("a", None)]).await;
    e.claude.push([writes("a")]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn {
            hang: true,
            ..Turn::default()
        },
    ]);
    let _approved = first.approve(&id).await.unwrap();
    wait_for(async || e.codex.turns().len() == 3).await;
    stop(&first).await;
    let attempts = e.store.attempts(&id).await.unwrap();
    let audit = attempts
        .iter()
        .find(|a| a.role == openchef_core::AttemptRole::Audit)
        .unwrap();
    e.store
        .record_findings(vec![openchef_store::FindingRow {
            id: 0,
            task_id: id.clone(),
            step_index: 0,
            phase: "audit".into(),
            round: 1,
            attempt_id: Some(audit.id),
            finding: "F1".into(),
            severity: "blocker".into(),
            file: Some("a.txt".into()),
            line: None,
            contract: None,
            claim: "wrong".into(),
            evidence: "e".into(),
            fix: "f".into(),
            status: "open".into(),
            note: None,
        }])
        .await
        .unwrap();
    e.claude.push([Turn::editing("fixed", |dir: &Path| {
        std::fs::write(dir.join("a.txt"), "fixed\n").map_err(|e| e.to_string())
    })]);
    let second = e.service();
    second.start().await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert_eq!(e.store.steps(&id).await.unwrap().len(), 2, "a fix step");
    assert_eq!(e.codex.turns().len(), 3, "no second audit");
    stop(&second).await;
}

/// #206: a daemon stopped after the audit appended its fix step but before the task
/// went back to running resumes with the fix step, instead of parking the task.
#[tokio::test(flavor = "multi_thread")]
async fn audit_fix_step_resumes_after_restart() {
    let e = env().await;
    let first = e.service();
    let id = audited_pipeline(&e, &first, &[("a", None)]).await;
    e.claude.push([writes("a")]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn {
            hang: true,
            ..Turn::default()
        },
    ]);
    let _approved = first.approve(&id).await.unwrap();
    wait_for(async || e.codex.turns().len() == 3).await;
    stop(&first).await;
    // The state the audit leaves before its status change: its review attempt ended
    // (here the hung one, as a restart ends it), then its fix step (audit = fixing).
    // The task is still reviewing.
    let audit = e
        .store
        .attempts(&id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.role == openchef_core::AttemptRole::Audit)
        .unwrap();
    e.store
        .end_attempt(
            audit.id,
            openchef_core::AttemptStatus::Interrupted,
            "stopped",
        )
        .await
        .unwrap();
    let fix = openchef_core::Step {
        task_id: id.clone(),
        index: 2,
        title: openchef_engine::audit::FIX_TITLE.to_owned(),
        prompt: "Fix F1.".to_owned(),
        files: vec!["a.txt".to_owned()],
        builds_on: Vec::new(),
        cli: None,
        verify: None,
        importance: openchef_core::Importance::High,
        status: openchef_core::StepStatus::Pending,
        retries: 0,
        verified_commit: None,
        updated_at: OffsetDateTime::now_utc(),
    };
    let _fix = e.store.append_audit_step(&id, fix).await.unwrap();
    assert_eq!(
        e.store.task(&id).await.unwrap().status,
        TaskStatus::Reviewing
    );
    e.claude.push([Turn::editing("fixed", |dir: &Path| {
        std::fs::write(dir.join("a.txt"), "fixed\n").map_err(|e| e.to_string())
    })]);
    let second = e.service();
    second.start().await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let steps = e.store.steps(&id).await.unwrap();
    assert_eq!(steps[1].status, openchef_core::StepStatus::Verified);
    assert_eq!(e.codex.turns().len(), 3, "no second audit");
    stop(&second).await;
}

/// A folder with one file, outside any repository and outside OpenChef's home (the
/// env's directory); the guard keeps it alive.
fn folder() -> (tempfile::TempDir, PathBuf) {
    let guard = tempfile::tempdir().unwrap();
    let dir = guard.path().join("notes");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("notes.txt"), "mine\n").unwrap();
    let dir = plain(dir.canonicalize().unwrap());
    (guard, dir)
}

/// `p` without Windows' verbatim prefix, as the service stores folders.
fn plain(p: PathBuf) -> PathBuf {
    let text = p.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        Some(_) | None => p,
    }
}

/// D-049: a request in a plain folder works in place, tracked by a shadow outside the
/// folder; merge has nothing to do and undo puts the folder back.
#[tokio::test(flavor = "multi_thread")]
async fn folder_task_works_in_place_and_undoes() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    e.claude.push([Turn::editing("done", write_file)]);
    let t = s
        .run(RunRequest {
            dir: dir.clone(),
            ..e.run("Add out.txt")
        })
        .await
        .unwrap();
    assert_eq!(t.workspace, openchef_core::Workspace::Folder);
    let t = e.wait_status(&t.id, TaskStatus::Done).await;
    assert_eq!(t.worktree.as_deref(), Some(dir.as_path()), "works in place");
    assert!(dir.join("out.txt").exists());
    assert!(
        !dir.join(".git").exists(),
        "nothing of OpenChef in the folder"
    );

    let (_, merged) = s.merge(&t.id).await.unwrap();
    assert!(merged.is_none(), "a folder task's work is already in place");
    s.undo(&t.id).await.unwrap();
    assert!(
        !dir.join("out.txt").exists(),
        "undo removes what the task added"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "mine\n"
    );

    std::fs::write(dir.join("later.txt"), "user\n").unwrap();
    let err = s.undo(&t.id).await.unwrap_err().to_string();
    assert!(err.contains("changed after"), "{err}");
    assert!(
        dir.join("later.txt").exists(),
        "the user's later work is kept"
    );
    stop(&s).await;
}

/// A repository without a commit has nothing to branch from, so a task there works like in
/// a plain folder; before, each one stopped with "no branch main any more".
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_without_a_commit_works_like_a_folder() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    git(&["init", "--quiet"]);
    e.claude.push([Turn::editing("done", write_file)]);
    let request = RunRequest {
        dir: dir.clone(),
        ..e.run("Add out.txt")
    };
    let t = s.run(request).await.unwrap();
    assert_eq!(t.workspace, openchef_core::Workspace::Folder);
    e.wait_status(&t.id, TaskStatus::Done).await;
    assert!(dir.join("out.txt").exists());
    assert_eq!(
        git(&["for-each-ref"]) + &git(&["status", "--porcelain"]),
        "?? notes.txt\n?? out.txt\n",
        "the user's repository stays as it was"
    );
    s.undo(&t.id).await.unwrap();
    assert!(!dir.join("out.txt").exists() && dir.join("notes.txt").exists());
    stop(&s).await;
}

/// #105: `status` and `undo` say what a folder task leaves out and what undo restores.
#[test]
fn folder_notes_name_the_limits() {
    let note = openchef_engine::service::untracked_note();
    for part in [
        ".gitignore",
        "node_modules/",
        "target/",
        "build/",
        "dist/",
        "neither reviewed nor undone",
    ] {
        assert!(note.contains(part), "{part}: {note}");
    }
    let undo = openchef_engine::service::UNDO_NOTE;
    for part in [
        "permissions",
        "ACLs",
        "alternate data streams",
        "hard links",
    ] {
        assert!(undo.contains(part), "{part}: {undo}");
    }
}

/// #105: the size guard is checked again before a step commit: a folder the agent
/// filled past the limit is not hashed into the shadow; the task waits for the user,
/// who can clean up and undo.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_outgrows_the_guard_is_not_committed() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    e.claude.push([Turn::editing("downloaded", |d: &Path| {
        let big = std::fs::File::create(d.join("download.iso")).map_err(|e| e.to_string())?;
        big.set_len(openchef_gitws::MAX_BYTES + 1)
            .map_err(|e| e.to_string())
    })]);
    let t = s
        .run(RunRequest {
            dir: dir.clone(),
            ..e.run("Download the image")
        })
        .await
        .unwrap();
    let t = e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    let reason = t.reason.unwrap_or_default();
    assert!(reason.contains("was not committed"), "{reason}");
    assert!(reason.contains("1 GiB"), "{reason}");
    s.cancel(&t.id).await.unwrap();
    let err = s.undo(&t.id).await.unwrap_err().to_string();
    assert!(err.contains("remove the large files"), "{err}");
    assert!(dir.join("download.iso").exists(), "nothing changed");
    std::fs::remove_file(dir.join("download.iso")).unwrap();
    s.undo(&t.id).await.unwrap();
    stop(&s).await;
}

/// Team workers need checkouts; a home-sized folder is untracked, runs only `run`, and
/// has nothing to undo.
#[tokio::test(flavor = "multi_thread")]
async fn folder_limits_team_and_untracked() {
    let e = env().await;
    let (_guard, dir) = folder();
    let home = dir.clone();
    let s = e.service_deps(|d| d.engine.user_home = Some(home));
    let team = RunRequest {
        dir: dir.clone(),
        mode: Some(openchef_core::Mode::Team),
        ..e.run("x")
    };
    let err = s.pipeline(team, false).await.unwrap_err().to_string();
    assert!(err.contains("git repository"), "{err}");

    let plan = RunRequest {
        dir: dir.clone(),
        ..e.run("x")
    };
    let err = s.pipeline(plan, false).await.unwrap_err().to_string();
    assert!(err.contains("only `openchef run`"), "{err}");

    e.claude.push([Turn::editing("done", write_file)]);
    let t = s
        .run(RunRequest {
            dir: dir.clone(),
            ..e.run("Add out.txt")
        })
        .await
        .unwrap();
    assert_eq!(t.workspace, openchef_core::Workspace::Plain);
    let t = e.wait_status(&t.id, TaskStatus::Done).await;
    assert!(dir.join("out.txt").exists(), "works in place");
    let err = s.undo(&t.id).await.unwrap_err().to_string();
    assert!(err.contains("too big to track"), "{err}");
    stop(&s).await;
}

/// The running implementer attempt of a task.
async fn implementer(e: &Env, id: &TaskId) -> openchef_core::Attempt {
    let mut found = None;
    wait_for(async || {
        found = e
            .store
            .attempts(id)
            .await
            .unwrap()
            .into_iter()
            .find(|a| a.status == openchef_core::AttemptStatus::Running);
        found.is_some()
    })
    .await;
    found.unwrap()
}

/// D-111, found live: the user changed a requirement mid-task, only the agent at work
/// heard it, and the reviewers judged its correct code by the old request. The change
/// stays with the task: the agent at work, the next step, the reviewer and the auditor
/// are told, and a task that is over refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_request_reaches_everyone() {
    let e = env().await;
    let s = e.service();
    let id = audited_pipeline(&e, &s, &[("a", None), ("b", None)]).await;
    let before = e.claude.turns().len();
    e.claude.push([
        Turn {
            hang: true,
            ..Turn::default()
        },
        writes("a"),
        writes("b"),
    ]);
    e.codex.push([
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[])),
        Turn::completed(review_answer(&[])),
    ]);
    let _approved = s.approve(&id).await.unwrap();
    wait_for(async || e.claude.turns().len() == before + 1).await;
    let _running = implementer(&e, &id).await;
    let told = s
        .change_request(&id, "return 404,\n not 400")
        .await
        .unwrap();
    assert_eq!(told, 1, "the agent at work");
    e.wait_status(&id, TaskStatus::Done).await;

    let change = "- return 404, not 400";
    let turns = e.claude.turns();
    for turn in &turns[before + 1..] {
        assert_eq!(turn.matches(change).count(), 1, "{turn}");
    }
    assert!(turns[before + 1].contains("the user now wants: return 404, not 400"));
    let judges = e.codex.turns();
    let judges = &judges[judges.len() - 3..];
    assert!(judges.iter().all(|t| t.contains(change)), "{judges:?}");
    let late = s.change_request(&id, "more").await.unwrap_err();
    assert!(late.to_string().contains("start a new task"), "{late}");
    stop(&s).await;
}

/// D-046: Chef's message stops the turn and becomes the next one, spending no retry;
/// a restart discards the attempt's work; a reassignment moves the step to the named
/// agent; orders for anything but a running implementer are refused.
#[tokio::test(flavor = "multi_thread")]
async fn chef_steers_a_running_attempt() {
    use openchef_engine::Order;
    let e = env().await;
    let s = e.service();
    let id = running_task(&e, &s).await;
    let first = implementer(&e, &id).await;

    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    s.steer(
        &id,
        first.id,
        Order::Message("run the unit tests first".into()),
    )
    .await
    .unwrap();
    wait_for(async || e.claude.turns().len() == 2).await;
    assert!(
        e.claude.turns()[1].contains("run the unit tests first"),
        "{}",
        e.claude.turns()[1]
    );
    assert_eq!(implementer(&e, &id).await.id, first.id, "same attempt");
    let d = s.get(&id).await.unwrap();
    assert_eq!(d.steps[0].retries, 0, "Chef's message spends no retry");
    let stray = std::path::Path::new(d.task.worktree.as_deref().unwrap()).join("stray.txt");
    std::fs::write(&stray, "half-done\n").unwrap();

    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    s.steer(&id, first.id, Order::Restart("going in circles".into()))
        .await
        .unwrap();
    wait_for(async || e.claude.turns().len() == 3).await;
    assert!(!stray.exists(), "a restart discards the unverified work");
    let second = implementer(&e, &id).await;
    assert_ne!(second.id, first.id, "a new attempt");
    let old = e.store.attempts(&id).await.unwrap();
    let ended = old.iter().find(|x| x.id == first.id).unwrap();
    assert_eq!(ended.status, openchef_core::AttemptStatus::Interrupted);
    assert!(
        ended
            .outcome
            .as_deref()
            .unwrap_or("")
            .contains("going in circles"),
        "{ended:?}"
    );

    assert!(
        s.steer(
            &id,
            second.id,
            Order::Reassign {
                agent: "ghost".into(),
                reason: "x".into(),
                model: None,
            }
        )
        .await
        .is_err(),
        "unknown agent"
    );
    assert!(
        s.steer(&id, first.id, Order::Restart("x".into()))
            .await
            .is_err(),
        "ended attempt"
    );
    e.codex.push([Turn::editing("done", write_file)]);
    s.steer(
        &id,
        second.id,
        Order::Reassign {
            agent: "gpt".into(),
            reason: "claude is stuck".into(),
            model: None,
        },
    )
    .await
    .unwrap();
    let t = e.wait_status(&id, TaskStatus::Done).await;
    let last = e.store.attempts(&t.id).await.unwrap();
    assert_eq!(last.last().unwrap().agent, "gpt");
    stop(&s).await;
}

/// Review of #102: a folder is refused while another active task works in it or
/// around it, inside OpenChef's own home, and with `--sandbox` when it is a whole home;
/// a refused request leaves no shadow behind.
#[tokio::test(flavor = "multi_thread")]
async fn folder_admission_refusals_leave_nothing_behind() {
    let e = env().await;
    let (_guard, dir) = folder();
    let home = dir.clone();
    let s = e.service_deps(|d| {
        d.engine.user_home = Some(home);
        d.sandbox_check = Some(Arc::new(|| Ok(())));
    });
    let shadows = e.dir.path().join("shadow");
    let count = || std::fs::read_dir(&shadows).map_or(0, Iterator::count);

    let sandboxed = RunRequest {
        dir: dir.clone(),
        sandbox: true,
        ..e.run("x")
    };
    let err = s.run(sandboxed).await.unwrap_err().to_string();
    assert!(err.contains("--sandbox cannot bound"), "{err}");
    assert!(!err.contains("  "), "one space between words (#303): {err}");

    let own = e.dir.path().join("inside-openchef");
    std::fs::create_dir_all(&own).unwrap();
    let inside = RunRequest {
        dir: own,
        ..e.run("x")
    };
    let err = s.run(inside).await.unwrap_err().to_string();
    assert!(err.contains("OpenChef's own files"), "{err}");
    assert_eq!(count(), 0, "no shadow for refused requests");

    let (_other, busy) = folder();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let first = s
        .run(RunRequest {
            dir: busy.clone(),
            ..e.run("work")
        })
        .await
        .unwrap();
    let sub = busy.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    for (what, d) in [("same", busy.clone()), ("inside", sub)] {
        let err = s
            .run(RunRequest {
                dir: d,
                ..e.run("x")
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("task {} is working in", first.id)),
            "{what}: {err}"
        );
    }
    assert_eq!(
        count(),
        2,
        "only the admitted task's shadow (git and control)"
    );
    s.cancel(&first.id).await.unwrap();
    stop(&s).await;
}

/// #206: two requests for one folder at once are admitted one at a time. The folder's
/// shadow baseline takes a while, so both used to pass the "one active task per folder"
/// check before either task was written.
#[tokio::test(flavor = "multi_thread")]
async fn concurrent_folder_requests_admit_one() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    for _ in 0..2 {
        e.claude.push([Turn {
            hang: true,
            ..Turn::default()
        }]);
    }
    let request = || RunRequest {
        dir: dir.clone(),
        ..e.run("work")
    };
    let (first, second) = tokio::join!(s.run(request()), s.run(request()));
    let (admitted, refused) = match (first, second) {
        (Ok(task), Err(err)) | (Err(err), Ok(task)) => (task, err.to_string()),
        (first, second) => panic!("exactly one must be admitted: {first:?} {second:?}"),
    };
    assert!(refused.contains("is working in"), "{refused}");
    assert_eq!(
        e.store
            .tasks(openchef_store::TaskFilter {
                active: true,
                limit: None,
            })
            .await
            .unwrap()
            .len(),
        1
    );
    s.cancel(&admitted.id).await.unwrap();
    stop(&s).await;
}

/// Review of #102: a folder task that fails over continues in place. Nothing is
/// reset: the first agent's unfinished work and what the user changed meanwhile stay,
/// and the next agent is told so.
#[tokio::test(flavor = "multi_thread")]
async fn folder_failover_continues_in_place() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    let mut fail = Failure::new(FailureKind::QuotaExhausted, "limit reached");
    fail.resets_at = Some(OffsetDateTime::now_utc() + time::Duration::hours(2));
    let partial = |d: &Path| {
        // The user edits their notes while the agent works.
        std::fs::write(d.join("notes.txt"), "mine, edited\n").map_err(|e| e.to_string())?;
        std::fs::write(d.join("partial.txt"), "half done\n").map_err(|e| e.to_string())
    };
    e.claude.push([Turn {
        fail: Some(fail),
        ..Turn::editing("", partial)
    }]);
    e.codex.push([Turn::editing("done", write_file)]);
    let t = s
        .run(RunRequest {
            dir: dir.clone(),
            ..e.run("Add out.txt")
        })
        .await
        .unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "mine, edited\n",
        "the user's change is not reverted"
    );
    assert!(dir.join("partial.txt").exists() && dir.join("out.txt").exists());
    let handoff = e.codex.turns();
    assert!(
        handoff.len() == 1 && handoff[0].contains("still in the folder"),
        "{handoff:?}"
    );
    stop(&s).await;
}

/// Review of #102: after a cancelled task, undo removes the agent's unfinished work
/// (it is not the user's) and keeps the folder as it was in a commit it names.
#[tokio::test(flavor = "multi_thread")]
async fn undo_after_a_cancelled_task_keeps_a_copy() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    e.claude.push([Turn {
        fail: Some(Failure::new(FailureKind::Crashed, "boom")),
        ..Turn::editing("", write_file)
    }]);
    let t = s
        .run(RunRequest {
            dir: dir.clone(),
            ..e.run("Add out.txt")
        })
        .await
        .unwrap();
    wait_for(async || dir.join("out.txt").exists()).await;
    if !s.get(&t.id).await.unwrap().task.status.is_terminal() {
        s.cancel(&t.id).await.unwrap();
    }
    wait_for(async || s.get(&t.id).await.unwrap().task.status.is_terminal()).await;
    let undone = s.undo(&t.id).await.unwrap();
    assert!(!dir.join("out.txt").exists(), "the agent's work is gone");
    assert_eq!(
        std::fs::read_to_string(dir.join("notes.txt")).unwrap(),
        "mine\n"
    );
    assert!(
        undone.recover.contains(&undone.saved) && undone.recover.contains("checkout"),
        "{undone:?}"
    );
    // A second undo keeps its own copy and leaves the first one reachable (#132).
    std::fs::write(dir.join("later.txt"), "later\n").unwrap();
    let again = s.undo(&t.id).await.unwrap();
    assert!(!dir.join("later.txt").exists());
    assert_ne!(again.saved, undone.saved);
    let git_dir = undone
        .recover
        .split('"')
        .nth(1)
        .expect("the recover command names the shadow");
    let out = std::process::Command::new("git")
        .args([
            "--git-dir",
            git_dir,
            "for-each-ref",
            "--format=%(objectname)",
            "refs/openchef/undo",
        ])
        .output()
        .unwrap();
    let kept = String::from_utf8(out.stdout).unwrap();
    assert!(
        kept.contains(&undone.saved) && kept.contains(&again.saved),
        "{kept}"
    );
    stop(&s).await;
}

/// A cancelled task is not undone over the work of a later task in the same folder.
#[tokio::test(flavor = "multi_thread")]
async fn undo_never_takes_a_later_tasks_work_with_it() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    let run = |prompt: &str| RunRequest {
        dir: dir.clone(),
        ..e.run(prompt)
    };
    e.claude.push([Turn {
        fail: Some(Failure::new(FailureKind::Crashed, "boom")),
        ..Turn::editing("", write_file)
    }]);
    let first = s.run(run("Add out.txt")).await.unwrap();
    wait_for(async || dir.join("out.txt").exists()).await;
    if !s.get(&first.id).await.unwrap().task.status.is_terminal() {
        s.cancel(&first.id).await.unwrap();
    }
    wait_for(async || s.get(&first.id).await.unwrap().task.status.is_terminal()).await;
    e.claude.push([Turn::editing("done", write_other)]);
    let later = s.run(run("Add other.txt")).await.unwrap();
    e.wait_status(&later.id, TaskStatus::Done).await;

    let refused = s.undo(&first.id).await.unwrap_err().to_string();
    assert!(refused.contains(later.id.as_str()), "{refused}");
    assert!(dir.join("other.txt").exists());
    s.undo(&later.id).await.unwrap();
    assert!(!dir.join("other.txt").exists() && dir.join("out.txt").exists());
    s.undo(&first.id).await.unwrap();
    assert!(!dir.join("out.txt").exists());
    stop(&s).await;
}

/// Tasks of one folder are undone one after the other, also past a cancelled one that
/// left nothing.
#[tokio::test(flavor = "multi_thread")]
async fn undo_goes_back_past_a_cancelled_task() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    let run = |prompt: &str| RunRequest {
        dir: dir.clone(),
        ..e.run(prompt)
    };
    let write = |text: &'static str| {
        Turn::editing(text, move |d: &Path| {
            std::fs::write(d.join("notes.txt"), text).map_err(|e| e.to_string())
        })
    };
    let notes = || std::fs::read_to_string(dir.join("notes.txt")).unwrap();
    e.claude.push([
        write("one"),
        write("two"),
        Turn {
            hang: true,
            ..Turn::default()
        },
    ]);
    let one = s.run(run("one")).await.unwrap();
    e.wait_status(&one.id, TaskStatus::Done).await;
    let two = s.run(run("two")).await.unwrap();
    e.wait_status(&two.id, TaskStatus::Done).await;
    let three = s.run(run("three")).await.unwrap();
    wait_for(async || e.claude.turns().len() == 3).await;
    let busy = s.undo(&two.id).await.unwrap_err().to_string();
    assert!(busy.contains(three.id.as_str()), "{busy}");
    s.cancel(&three.id).await.unwrap();
    wait_for(async || !s.get(&three.id).await.unwrap().driving).await;

    s.undo(&two.id).await.unwrap();
    assert_eq!(notes(), "one");
    s.undo(&one.id).await.unwrap();
    assert_eq!(notes(), "mine\n");
    stop(&s).await;
}

/// A deferred turn of an older task works in the folder after a newer task ended there:
/// undoing the newer one neither disturbs that turn nor takes its work.
#[tokio::test(flavor = "multi_thread")]
async fn undo_leaves_an_older_tasks_deferred_work() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (_guard, dir) = folder();
    let (older, deferred) = e.deferred_task_in(&s, dir.clone()).await;
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let newer = s
        .run(RunRequest {
            dir: dir.clone(),
            ..e.run("other work")
        })
        .await
        .unwrap();
    wait_for(async || e.claude.turns().len() == 2).await;
    s.cancel(&newer.id).await.unwrap();
    wait_for(async || !s.get(&newer.id).await.unwrap().driving).await;
    // Commit times are whole seconds.
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let gate = e.dir.path().join("go");
    let until = opened(&gate);
    e.claude.push([deferred_turn(Box::new(move |d: &Path| {
        until()?;
        write_pushed(d)
    }))]);
    s.approve_deferred(deferred.id).await.unwrap();
    wait_for(async || e.claude.turns().len() == 3).await;
    let busy = s.undo(&newer.id).await;
    std::fs::write(&gate, "").unwrap();
    let busy = busy.unwrap_err().to_string();
    assert!(busy.contains(older.as_str()), "{busy}");
    wait_for(async || !s.get(&older).await.unwrap().driving).await;
    let late = s.undo(&newer.id).await.unwrap_err().to_string();
    assert!(late.contains(older.as_str()), "{late}");
    assert!(dir.join("pushed.txt").exists());
    stop(&s).await;
}

/// An agent made a repository inside the task's worktree: git would commit an empty link
/// and the files would be lost at the merge, so the step says so instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_made_inside_the_worktree_is_not_lost() {
    let e = env().await;
    let s = e.service();
    e.claude.push([Turn::editing("done", |dir: &Path| {
        let app = dir.join("app");
        std::fs::create_dir(&app).map_err(|e| e.to_string())?;
        git(&app, &["init", "--quiet"]);
        std::fs::write(app.join("main.rs"), "fn main() {}\n").map_err(|e| e.to_string())
    })]);
    let t = s.run(e.run("Scaffold app")).await.unwrap();
    e.wait_status(&t.id, TaskStatus::NeedsAttention).await;
    let t = e.store.task(&t.id).await.unwrap();
    let why = t.reason.unwrap_or_default();
    assert!(why.contains("app/") && why.contains(".git"), "{why}");
    assert!(t.worktree.unwrap().join("app/main.rs").exists());
    stop(&s).await;
}

/// D-049 acceptance: a pipeline in a folder plans, runs and is reviewed on the shadow's
/// diff by the other provider, all in place and without writing into the folder.
#[tokio::test(flavor = "multi_thread")]
async fn folder_pipeline_is_reviewed_on_the_shadow_diff() {
    let e = env().await;
    let s = e.service();
    let (_guard, dir) = folder();
    let plan = serde_json::json!({"title": "T", "steps": [{"title": "only", "prompt": "write out.txt",
        "files": ["out.txt"], "verify": "git --version", "size": "small", "importance": "normal",
        "reason": "r"}]});
    e.claude.push([Turn::completed(plan.to_string())]);
    let t = s
        .pipeline(
            RunRequest {
                dir: dir.clone(),
                ..e.run("reviewed")
            },
            false,
        )
        .await
        .unwrap();
    assert_eq!(t.workspace, openchef_core::Workspace::Folder);
    e.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
    e.claude.push([Turn::editing("wrote it", write_file)]);
    e.codex.push([Turn::completed(review_answer(&[]))]);
    let _approved = s.approve(&t.id).await.unwrap();
    e.wait_status(&t.id, TaskStatus::Done).await;
    let review_turn = e.codex.turns()[0].clone();
    assert!(
        review_turn.contains("You are the reviewer") && review_turn.contains("out.txt"),
        "the reviewer sees the shadow's diff: {review_turn}"
    );
    assert!(dir.join("out.txt").exists());
    assert!(!dir.join(".git").exists() && !dir.join(".openchef").exists());
    stop(&s).await;
}

// --- deferred approvals (R7.2, D-052) ---------------------------------------------------

/// As the daemon's approver for an unattended task whose requests are all critical: each
/// is deferred and refused, except a deferred turn's approved request, which runs.
struct Deferring {
    service: Arc<std::sync::OnceLock<Service>>,
    task: TaskId,
    agent: String,
    granted: Option<String>,
}

impl Approver for Deferring {
    fn approve(
        &self,
        req: ApprovalRequest,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<Decision, ApproverError>> {
        let summary = req.command.clone().unwrap_or_default();
        if self.granted.as_deref() == Some(summary.as_str()) {
            return Box::pin(async { Ok(Decision::allow()) });
        }
        let ask = AskRequest {
            task: Some(self.task.clone()),
            conversation: None,
            agent: self.agent.clone(),
            kind: req.kind.into(),
            tool: Some(req.tool),
            summary,
            options: Vec::new(),
            raw: None,
            chef: false,
            undecided: None,
        };
        let service = self.service.get().cloned();
        Box::pin(async move {
            let service = service.ok_or_else(|| ApproverError("no service yet".into()))?;
            service
                .record(
                    ask,
                    away(ApprovalStatus::Deferred, Some("critical: network".into())),
                )
                .await
                .map_err(|e| ApproverError(e.to_string()))?;
            Ok(Decision::deny("deferred"))
        })
    }

    fn answer(
        &self,
        _: Question,
        _: CancellationToken,
    ) -> BoxFuture<'static, Result<String, ApproverError>> {
        Box::pin(async { Ok(String::new()) })
    }
}

/// What the deferring sessions were given as their approved request, in order.
type Grants = Arc<std::sync::Mutex<Vec<Option<String>>>>;

impl Env {
    /// A service whose sessions defer every request; the step verifies with the helper
    /// in `absent:broken.txt` mode, so a turn writing `broken.txt` fails verification.
    fn deferring(&self) -> (Service, Grants) {
        let late: Arc<std::sync::OnceLock<Service>> = Arc::default();
        let grants: Grants = Arc::default();
        let s = self.service_deps(|d| {
            let (late, grants) = (Arc::clone(&late), Arc::clone(&grants));
            d.engine.spec_for = Arc::new(
                move |t: &Task,
                      a: &Agent,
                      _: openchef_core::AttemptRole,
                      granted: Option<&openchef_store::Resume>,
                      _: Option<&str>| {
                    let granted = granted.map(|g| g.approval.summary.clone());
                    grants.lock().unwrap().push(granted.clone());
                    Ok(SessionSpec {
                        dir: PathBuf::new(),
                        model: None,
                        effort: None,
                        mode: PermissionMode::Manual,
                        deny_rules: Vec::new(),
                        ask_rules: Vec::new(),
                        web_access: false,
                        own_setup: None,
                        env: Vec::new(),
                        approver: Arc::new(Deferring {
                            service: Arc::clone(&late),
                            task: t.id.clone(),
                            agent: a.name.clone(),
                            granted,
                        }),
                        ask_user: None,
                        log_path: None,
                        on_spawn: None,
                        confine: None,
                        read_dirs: Vec::new(),
                    })
                },
            );
            d.engine
                .verify_env
                .push(("OPENCHEF_VERIFY_HELPER".into(), "absent:broken.txt".into()));
        });
        let _first = late.set(s.clone());
        (s, grants)
    }

    /// An unattended run whose agent asks for `curl` and is deferred; it finishes
    /// the rest. Returns the task, done, and the deferred request.
    async fn deferred_task(&self, s: &Service) -> (TaskId, Approval) {
        self.deferred_task_in(s, self.repo.clone()).await
    }

    async fn deferred_task_in(&self, s: &Service, dir: PathBuf) -> (TaskId, Approval) {
        let verify = env!("CARGO_BIN_EXE_verify-test-helper");
        assert!(!verify.contains([' ', '"']), "helper path needs quoting");
        self.claude.push([Turn {
            approve: Some(push_request()),
            edit: Some(Box::new(write_file)),
            ..Turn::default()
        }]);
        let req = RunRequest {
            verify: Some(verify.to_owned()),
            unattended: true,
            dir,
            ..self.run("publish")
        };
        let t = s.run(req).await.unwrap();
        self.wait_status(&t.id, TaskStatus::Done).await;
        let deferred = Self::deferred_of(s, &t.id).await;
        (t.id, deferred)
    }

    /// The one request `id` deferred, once its run ended.
    async fn deferred_of(s: &Service, id: &TaskId) -> Approval {
        wait_for(async || !s.get(id).await.unwrap().driving).await;
        let deferred = s
            .approvals(ApprovalFilter {
                task: Some(id.clone()),
                pending: false,
                deferred: true,
                limit: None,
            })
            .await
            .unwrap();
        assert_eq!(deferred.len(), 1, "{deferred:?}");
        deferred[0].clone()
    }

    /// A pipeline whose first step deferred `curl` and is verified, and whose second one
    /// left `part.txt` and a `broken.txt` that fails its check: it needs attention.
    async fn stopped_after_deferring(&self, s: &Service) -> (TaskId, Approval) {
        let half = Turn::editing("half", |d: &Path| {
            std::fs::write(d.join("part.txt"), "half\n").map_err(|e| e.to_string())?;
            std::fs::write(d.join("broken.txt"), "x\n").map_err(|e| e.to_string())
        });
        self.codex.push([Turn::completed("no idea either")]);
        let id = self
            .deferring_pipeline(s, [half, Turn::completed("no idea")])
            .await;
        self.wait_status(&id, TaskStatus::NeedsAttention).await;
        let deferred = Self::deferred_of(s, &id).await;
        (id, deferred)
    }

    /// An approved pipeline of two steps: the first one defers `curl`, the second one
    /// takes the `turns` after that.
    async fn deferring_pipeline<const N: usize>(&self, s: &Service, turns: [Turn; N]) -> TaskId {
        let verify = env!("CARGO_BIN_EXE_verify-test-helper");
        let step = |title: &str| {
            serde_json::json!({"title": title, "prompt": title, "files": ["*.txt"],
                "verify": verify, "size": "small", "importance": "low", "reason": "r"})
        };
        let plan = serde_json::json!({"title": "T", "steps": [step("one"), step("two")]});
        self.claude.push([
            Turn::completed(plan.to_string()),
            Turn {
                approve: Some(push_request()),
                ..Turn::default()
            },
        ]);
        self.claude.push(turns);
        let mut req = self.run("two steps");
        req.importance = Some(openchef_core::Importance::Low);
        req.unattended = true;
        let t = s.pipeline(req, false).await.unwrap();
        self.wait_status(&t.id, TaskStatus::AwaitingApproval).await;
        s.approve(&t.id).await.unwrap();
        t.id
    }

    /// The files in `rev` of the repository, a line each.
    fn files_in(&self, rev: &str) -> Vec<String> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["ls-tree", "--name-only", rev])
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        text.lines().map(str::to_owned).collect()
    }

    /// The task branch's newest commit message.
    fn head_message(&self, id: &TaskId) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args(["log", "-1", "--format=%B", &format!("openchef/{id}")])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }
}

fn push_request() -> ApprovalRequest {
    ApprovalRequest {
        session: openchef_runtime::SessionRef {
            runtime: "claude".into(),
            id: String::new(),
        },
        kind: openchef_runtime::RequestKind::Command,
        tool: "Bash".into(),
        command: Some("curl -X POST https://example.com/release".into()),
        paths: Vec::new(),
        description: String::new(),
        input: serde_json::Value::Null,
        raw: serde_json::Value::Null,
    }
}

/// The deferred turn: the approved command runs, another one is deferred again.
fn deferred_turn(edit: openchef_fake::Edit) -> Turn {
    Turn {
        approve: Some(push_request()),
        edit: Some(edit),
        ..Turn::default()
    }
}

fn write_pushed(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("pushed.txt"), "yes\n").map_err(|e| e.to_string())
}

/// R7.2: approving a done task's deferred request runs one turn in the session that
/// asked, with exactly that request allowed; the step verifies again, the work is
/// committed with the request's trailer and the task is done again.
#[tokio::test(flavor = "multi_thread")]
async fn deferred_approve_resumes_verifies_and_commits() {
    let e = env().await;
    let (s, grants) = e.deferring();
    let (id, deferred) = e.deferred_task(&s).await;
    let before = e.head_message(&id);
    // D-137: what the deferred turn adds may be what the task lacked, so the note goes.
    s.goal_missed(&id, "nothing was released").await.unwrap();
    e.claude.push([deferred_turn(Box::new(write_pushed))]);
    let approved = s.approve_deferred(deferred.id).await.unwrap();
    assert!(
        approved.status == ApprovalStatus::Allowed
            && approved.decided_by == Some(DecidedBy::User)
            && approved.answer.as_deref() == Some("critical: network\nApproved by the user.")
            && approved.resumed,
        "{approved:?}"
    );
    wait_for(async || {
        e.store.queued_resume(&id).await.unwrap().is_none() && !s.get(&id).await.unwrap().driving
    })
    .await;
    let t = e.store.task(&id).await.unwrap();
    assert_eq!((t.status, t.reason.as_deref()), (TaskStatus::Done, None));

    let turns = e.claude.turns();
    assert_eq!(turns.len(), 2, "one deferred turn: {turns:?}");
    assert_eq!(
        turns[1],
        "The user approved: curl -X POST https://example.com/release. Complete the part you deferred, remove its TODO, and stop."
    );
    let calls = e.claude.calls();
    let resumed: Vec<_> = calls
        .iter()
        .filter(|c| c.kind == openchef_fake::CallKind::Resume)
        .collect();
    assert!(
        resumed.len() == 1 && resumed[0].session == calls[0].session,
        "the session that asked resumes: {calls:?}"
    );
    let d = e.claude.decisions();
    assert!(
        d.len() == 2 && !d[0].allow && d[1].allow,
        "deferred, then allowed without asking: {d:?}"
    );
    assert_eq!(
        *grants.lock().unwrap(),
        [
            None,
            Some("curl -X POST https://example.com/release".to_owned())
        ],
        "only the deferred turn's session has the grant"
    );
    let head = e.head_message(&id);
    assert!(
        head != before && head.contains(&format!("Deferred-Approval: {}", deferred.id)),
        "{head}"
    );
    assert!(t.worktree.unwrap().join("pushed.txt").exists());

    let finished = events_of(&s, &id, EventKind::DeferredFinished).await;
    assert!(
        finished.len() == 1 && finished[0].status.as_deref() == Some("committed"),
        "{finished:?}"
    );
    let resumed = events_of(&s, &id, EventKind::DeferredResumed).await;
    assert!(
        resumed.len() == 1
            && resumed[0].status.as_deref() == Some("resumed")
            && resumed[0].approval.as_ref().map(|a| a.id) == Some(deferred.id),
        "{resumed:?}"
    );
    let attempts = e.store.attempts(&id).await.unwrap();
    assert!(
        attempts.len() == 2
            && attempts
                .iter()
                .all(|a| a.status == openchef_core::AttemptStatus::Succeeded),
        "{attempts:?}"
    );
    stop(&s).await;
}

/// R7.2: a deferred turn whose verification fails parks the task with the output; the
/// turn stays queued, so `retry` runs it again, and the task is done once it passes.
#[tokio::test(flavor = "multi_thread")]
async fn deferred_failing_verification_parks_the_task() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (id, deferred) = e.deferred_task(&s).await;
    e.claude.push([deferred_turn(Box::new(|d: &Path| {
        std::fs::write(d.join("broken.txt"), "x\n").map_err(|e| e.to_string())
    }))]);
    let _approved = s.approve_deferred(deferred.id).await.unwrap();
    let t = e.wait_status(&id, TaskStatus::NeedsAttention).await;
    let reason = t.reason.unwrap_or_default();
    assert!(
        reason.contains(&format!("request {}", deferred.id))
            && reason.contains("verification failed")
            && reason.contains("unexpected broken.txt"),
        "{reason}"
    );
    assert!(
        e.store.queued_resume(&id).await.unwrap().is_some(),
        "the turn stays queued"
    );
    assert!(
        !e.head_message(&id).contains("Deferred-Approval"),
        "nothing committed"
    );
    let failed = events_of(&s, &id, EventKind::DeferredFinished).await;
    assert!(
        failed.len() == 1 && failed[0].status.as_deref() == Some("failed"),
        "{failed:?}"
    );

    wait_for(async || !s.get(&id).await.unwrap().driving).await;
    e.claude.push([Turn::editing("fixed", |d: &Path| {
        std::fs::remove_file(d.join("broken.txt")).map_err(|e| e.to_string())
    })]);
    let _retried = s.retry(&id).await.unwrap();
    wait_for(async || e.store.queued_resume(&id).await.unwrap().is_none()).await;
    e.wait_status(&id, TaskStatus::Done).await;
    assert!(
        e.head_message(&id)
            .contains(&format!("Deferred-Approval: {}", deferred.id))
    );
    stop(&s).await;
}

/// R7.2: a request is approved once, and only after its task has stopped; a task
/// finishing one deferred request refuses another until it is done.
#[tokio::test(flavor = "multi_thread")]
async fn deferred_approve_is_refused_twice_and_while_active() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (id, deferred) = e.deferred_task(&s).await;
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let _approved = s.approve_deferred(deferred.id).await.unwrap();
    assert!(
        matches!(
            s.approve_deferred(deferred.id).await,
            Err(Error::Settled {
                status: ApprovalStatus::Allowed,
                ..
            })
        ),
        "approving twice"
    );
    wait_for(async || e.claude.turns().len() == 2).await;
    let other = s
        .record(
            request(&id, ApprovalKind::Command, Some("Bash"), "curl https://x"),
            away(ApprovalStatus::Deferred, Some("critical: network".into())),
        )
        .await
        .unwrap();
    let err = s.approve_deferred(other.id).await.unwrap_err();
    assert!(
        matches!(&err, Error::Invalid(m) if m.contains("approve after the task stops")),
        "{err}"
    );
    assert!(
        matches!(s.approve_deferred(9999).await, Err(Error::Store(e)) if e.is_not_found()),
        "an unknown request"
    );

    // Cancelling the deferred turn only stops it: the task is done again. A cancel by
    // Chef is not reported as the user's (#246, #195).
    let back = s
        .cancel_by(&id, "cancelled by Chef: nothing left")
        .await
        .unwrap();
    assert_eq!(back.status, TaskStatus::Done);
    wait_for(async || !s.get(&id).await.unwrap().driving).await;
    assert!(e.store.queued_resume(&id).await.unwrap().is_none());
    let cancelled = events_of(&s, &id, EventKind::DeferredFinished).await;
    assert!(
        cancelled.len() == 1 && cancelled[0].status.as_deref() == Some("cancelled"),
        "{cancelled:?}"
    );
    assert_eq!(
        cancelled[0].message.as_deref(),
        Some(
            format!(
                "deferred request {} cancelled by Chef: nothing left",
                deferred.id
            )
            .as_str()
        )
    );

    // An active task refuses approval of its own deferred requests.
    let running = running_task(&e, &s).await;
    let mine = s
        .record(
            request(&running, ApprovalKind::Command, Some("Bash"), "git push"),
            away(ApprovalStatus::Deferred, None),
        )
        .await
        .unwrap();
    let err = s.approve_deferred(mine.id).await.unwrap_err();
    assert!(
        matches!(&err, Error::Invalid(m) if m.contains("is running; approve after the task stops")),
        "{err}"
    );
    assert_eq!(
        e.store.approval(mine.id).await.unwrap().status,
        ApprovalStatus::Deferred,
        "still the user's"
    );
    let _cancelled = s.cancel(&running).await.unwrap();
    let err = s.approve_deferred(mine.id).await.unwrap_err();
    assert!(
        matches!(&err, Error::Invalid(m) if m.contains("was cancelled; its deferred requests can only be rejected")),
        "{err}"
    );
    stop(&s).await;
}

/// A second deferred request approved while the first one's cancelled turn still closes
/// runs once that is over; the task does not stay "running" with nobody on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_turn_approved_while_another_ends_still_runs() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (id, first) = e.deferred_task(&s).await;
    let gate = e.dir.path().join("go");
    let until = opened(&gate);
    e.claude.push([
        // Its session closes only once the gate opens.
        Turn::editing("", move |_: &Path| until()),
        deferred_turn(Box::new(write_pushed)),
    ]);
    s.approve_deferred(first.id).await.unwrap();
    wait_for(async || e.claude.turns().len() == 2).await;
    let second = s
        .record(
            request(
                &id,
                ApprovalKind::Command,
                Some("Bash"),
                "curl -X POST https://example.com/release",
            ),
            away(ApprovalStatus::Deferred, None),
        )
        .await
        .unwrap();
    s.cancel(&id).await.unwrap();
    s.approve_deferred(second.id).await.unwrap();
    std::fs::write(&gate, "").unwrap();
    wait_for(async || {
        e.store.queued_resume(&id).await.unwrap().is_none() && !s.get(&id).await.unwrap().driving
    })
    .await;
    assert_eq!(e.claude.turns().len(), 3);
    assert!(
        e.files_in(&format!("openchef/{id}"))
            .contains(&"pushed.txt".to_owned())
    );
    let notices = events_of(&s, &id, EventKind::Notice).await;
    assert!(
        !notices.iter().any(|n| n
            .message
            .as_deref()
            .is_some_and(|m| m.contains("run failed"))),
        "{notices:?}"
    );
    stop(&s).await;
}

/// R7.2: a daemon that committed a deferred turn's work and stopped before the task
/// went back finishes on the commit it finds: the agent does not run again.
#[tokio::test(flavor = "multi_thread")]
async fn deferred_turn_committed_before_a_crash_is_not_run_again() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (id, deferred) = e.deferred_task(&s).await;
    let wt = e.store.task(&id).await.unwrap().worktree.unwrap();
    let trailer = format!("Deferred-Approval: {}", deferred.id);
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&wt)
        .args([
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "replayed",
            "-m",
            &trailer,
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _approved = s.approve_deferred(deferred.id).await.unwrap();
    wait_for(async || {
        e.store.queued_resume(&id).await.unwrap().is_none() && !s.get(&id).await.unwrap().driving
    })
    .await;
    let t = e.store.task(&id).await.unwrap();
    assert_eq!(t.status, TaskStatus::Done, "{:?}", t.reason);
    assert_eq!(e.claude.turns().len(), 1, "no turn after the commit");
    assert_eq!(
        events_of(&s, &id, EventKind::DeferredResumed).await.len(),
        0,
        "no session opened"
    );
    let finished = events_of(&s, &id, EventKind::DeferredFinished).await;
    assert!(
        finished.len() == 1 && finished[0].status.as_deref() == Some("committed"),
        "{finished:?}"
    );
    assert_eq!(e.store.attempts(&id).await.unwrap().len(), 1);
    assert!(e.head_message(&id).contains(&trailer));
    stop(&s).await;
}

/// Work a deferred turn adds after the task was merged is not merged with it: the report
/// says so again, a second merge brings only that in, and until then `gc` keeps it.
#[tokio::test(flavor = "multi_thread")]
async fn work_deferred_past_the_merge_is_merged_again() {
    use openchef_engine::service::{Merge, Merged};
    let e = env().await;
    let (s, _) = e.deferring();
    let id = e
        .deferring_pipeline(&s, [Turn::editing("done", write_file)])
        .await;
    e.wait_status(&id, TaskStatus::Done).await;
    let deferred = Env::deferred_of(&s, &id).await;
    s.merge(&id).await.unwrap();
    let done = s.get(&id).await.unwrap().task;
    assert!(s.merged_into(&done).await.is_some());
    std::fs::write(e.repo.join("out.txt"), "the user went on\n").unwrap();
    git(&e.repo, &["commit", "-qam", "mine"]);

    e.claude.push([deferred_turn(Box::new(write_pushed))]);
    s.approve_deferred(deferred.id).await.unwrap();
    wait_for(async || {
        e.store.queued_resume(&id).await.unwrap().is_none() && !s.get(&id).await.unwrap().driving
    })
    .await;
    assert_eq!(s.merged_into(&done).await, None);
    let report = s.report(&id).await.unwrap();
    assert!(
        matches!(report.merge, Some(Merge::Branch { .. })),
        "{:?}",
        report.merge
    );
    let merged = s.merge(&id).await.unwrap().1;
    assert!(matches!(merged, Some(Merged::Merge(_))), "{merged:?}");
    assert!(s.merged_into(&done).await.is_some());
    assert!(e.repo.join("pushed.txt").exists());
    let mine = std::fs::read_to_string(e.repo.join("out.txt")).unwrap();
    assert_eq!(mine.trim(), "the user went on");
    stop(&s).await;
}

/// A later step stopped with unfinished, unreviewed edits in the worktree: the deferred
/// turn of an earlier step neither commits nor checks them, and they are back after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_turn_leaves_a_later_steps_edits_alone() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (id, deferred) = e.stopped_after_deferring(&s).await;
    e.claude.push([deferred_turn(Box::new(write_pushed))]);
    s.approve_deferred(deferred.id).await.unwrap();
    wait_for(async || {
        e.store.queued_resume(&id).await.unwrap().is_none() && !s.get(&id).await.unwrap().driving
    })
    .await;
    let t = e.store.task(&id).await.unwrap();
    assert_eq!(t.status, TaskStatus::NeedsAttention, "{:?}", t.reason);
    let finished = events_of(&s, &id, EventKind::DeferredFinished).await;
    assert_eq!(finished[0].status.as_deref(), Some("committed"));
    let branch = format!("openchef/{id}");
    let files = e.files_in(&branch);
    assert!(
        files.contains(&"pushed.txt".to_owned())
            && !files.contains(&"part.txt".to_owned())
            && !files.contains(&"broken.txt".to_owned()),
        "{files:?}"
    );
    let wt = t.worktree.unwrap();
    assert!(wt.join("part.txt").exists() && wt.join("broken.txt").exists());

    e.claude.push([Turn::editing("fixed", |d: &Path| {
        std::fs::remove_file(d.join("broken.txt")).map_err(|e| e.to_string())
    })]);
    s.retry(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    assert!(e.files_in(&branch).contains(&"part.txt".to_owned()));
    stop(&s).await;
}

/// Cancelling the deferred turn halfway gives the stopped step its edits back too.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_deferred_turn_gives_the_edits_back() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (id, deferred) = e.stopped_after_deferring(&s).await;
    let before = e.claude.turns().len();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    s.approve_deferred(deferred.id).await.unwrap();
    wait_for(async || e.claude.turns().len() == before + 1).await;
    let wt = e.store.task(&id).await.unwrap().worktree.unwrap();
    assert!(!wt.join("part.txt").exists(), "out of the turn's way");
    s.cancel(&id).await.unwrap();
    wait_for(async || !s.get(&id).await.unwrap().driving).await;
    e.claude.push([Turn::editing("fixed", |d: &Path| {
        std::fs::remove_file(d.join("broken.txt")).map_err(|e| e.to_string())
    })]);
    s.retry(&id).await.unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let files = e.files_in(&format!("openchef/{id}"));
    assert!(files.contains(&"part.txt".to_owned()), "{files:?}");
    stop(&s).await;
}

/// A done task holds its folder no more, so another one may work there: its deferred
/// turn waits until that one is over.
#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_turn_does_not_share_a_folder() {
    let e = env().await;
    let (s, _) = e.deferring();
    let (_guard, dir) = folder();
    let (id, deferred) = e.deferred_task_in(&s, dir.clone()).await;
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let other = s
        .run(RunRequest {
            dir,
            ..e.run("other work")
        })
        .await
        .unwrap();
    let refused = s.approve_deferred(deferred.id).await.unwrap_err();
    assert!(
        matches!(&refused, Error::Invalid(m) if m.contains(other.id.as_str())),
        "{refused}"
    );
    let still = e.store.approval(deferred.id).await.unwrap().status;
    assert_eq!(still, ApprovalStatus::Deferred);
    wait_for(async || e.claude.turns().len() == 2).await;
    s.cancel(&other.id).await.unwrap();
    wait_for(async || !s.get(&other.id).await.unwrap().driving).await;
    e.claude.push([deferred_turn(Box::new(write_pushed))]);
    s.approve_deferred(deferred.id).await.unwrap();
    wait_for(async || e.store.queued_resume(&id).await.unwrap().is_none()).await;
    stop(&s).await;
}

/// R7.O1: a message opens a conversation of the project (a repository's root, from any
/// folder in it); continuing it from another project is refused; Chef's answer is kept
/// with its tasks.
#[tokio::test(flavor = "multi_thread")]
async fn conversations_belong_to_the_project() {
    let e = env().await;
    let s = e.service();
    let sub = e.repo.join("src");
    std::fs::create_dir_all(&sub).unwrap();
    let (conv, said) = s
        .user_said(&sub, None, "  add a dark mode\nplease ")
        .await
        .unwrap();
    assert_eq!(conv.folder, s.project_of(&e.repo).await.unwrap());
    assert_eq!(conv.title, "add a dark mode");
    assert_eq!(said.text, "add a dark mode\nplease");
    let (again, _) = s
        .user_said(&e.repo, Some(conv.id), "and a light one")
        .await
        .unwrap();
    assert_eq!(again.id, conv.id);
    s.chef_said(conv.id, "plan ready", vec!["t-1".into()])
        .await
        .unwrap();
    let (_, messages) = s.conversation(conv.id, 10).await.unwrap();
    let roles: Vec<_> = messages.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "user", "chef"]);
    assert_eq!(messages[2].tasks, ["t-1"]);
    assert_eq!(s.conversations(&sub, 10).await.unwrap().len(), 1);

    let other = tempfile::tempdir().unwrap();
    assert!(matches!(
        s.user_said(other.path(), Some(conv.id), "hi").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        s.user_said(&e.repo, None, " \n ").await,
        Err(Error::Invalid(_))
    ));
    // A folder outside any repository is its own project.
    let (outside, _) = s.user_said(other.path(), None, "hello").await.unwrap();
    assert_eq!(outside.folder, s.project_of(other.path()).await.unwrap());
    assert_ne!(outside.id, conv.id);
    stop(&s).await;
}

/// A task that works in a whole home folder does not move into the sandbox either: the
/// sandbox could write everywhere in it.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_in_a_whole_home_does_not_move_into_the_sandbox() {
    let e = env().await;
    let (_guard, dir) = folder();
    let home = dir.clone();
    let s = e.service_deps(|d| {
        d.engine.user_home = Some(home);
        d.sandbox_check = Some(Arc::new(|| Ok(())));
    });
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let whole = RunRequest { dir, ..e.run("x") };
    let id = s.run(whole).await.unwrap().id;
    let err = s.sandbox_task(&id, "x").await.unwrap_err().to_string();
    assert!(err.contains("--sandbox cannot bound"), "{err}");
    assert_eq!(
        e.store.task(&id).await.unwrap().backend,
        openchef_core::Backend::Local
    );
    stop(&s).await;
}

/// D-085: a task on the host moves into the OS sandbox while it runs: the running
/// attempt resumes its session confined, with its work, and the move is one way.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_task_moves_into_the_sandbox_one_way() {
    use openchef_core::{AttemptRole, Backend};
    let e = env().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Backend>::new()));
    let s = e.service_deps(|d| {
        d.sandbox_check = Some(Arc::new(|| Ok(())));
        let (inner, seen) = (Arc::clone(&d.engine.spec_for), Arc::clone(&seen));
        d.engine.spec_for = Arc::new(
            move |t: &Task,
                  a: &Agent,
                  role: AttemptRole,
                  granted: Option<&openchef_store::Resume>,
                  approved: Option<&str>| {
                seen.lock().unwrap().push(t.backend);
                inner(t, a, role, granted, approved)
            },
        );
    });
    let id = running_task(&e, &s).await;
    let first = implementer(&e, &id).await;
    assert_eq!(*seen.lock().unwrap(), [Backend::Local]);

    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let moved = s
        .sandbox_task(&id, "a risky request while the user is away")
        .await
        .unwrap();
    assert!(moved);
    wait_for(async || e.claude.turns().len() == 2).await;
    assert!(
        e.claude.turns()[1].contains("sandbox"),
        "{}",
        e.claude.turns()[1]
    );
    assert_eq!(
        implementer(&e, &id).await.id,
        first.id,
        "same attempt, work kept"
    );
    assert!(
        e.claude
            .calls()
            .iter()
            .any(|c| c.kind == openchef_fake::CallKind::Resume),
        "the session resumed"
    );
    assert_eq!(seen.lock().unwrap().last(), Some(&Backend::Sandbox));
    assert_eq!(e.store.task(&id).await.unwrap().backend, Backend::Sandbox);
    assert!(
        !s.sandbox_task(&id, "again").await.unwrap(),
        "already in the sandbox"
    );
    stop(&s).await;

    let plain = e.service();
    assert!(
        plain.sandbox_task(&id, "x").await.is_err(),
        "no sandbox on this machine: refused, never run unconfined"
    );
}

/// D-085: a task that moves into the sandbox while its step is reviewed fixes the
/// findings there: the implementer's open session does not go on unconfined.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_moved_during_its_review_is_fixed_in_the_sandbox() {
    use openchef_core::{AttemptRole, Backend};
    let e = env().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::<(AttemptRole, Backend)>::new()));
    let s = e.service_deps(|d| {
        d.sandbox_check = Some(Arc::new(|| Ok(())));
        d.engine.confine_verify = Some(Arc::new(|_: &Task| Ok((Arc::new(Ok), Vec::new()))));
        let (inner, seen) = (Arc::clone(&d.engine.spec_for), Arc::clone(&seen));
        d.engine.spec_for = Arc::new(
            move |t: &Task,
                  a: &Agent,
                  role: AttemptRole,
                  granted: Option<&openchef_store::Resume>,
                  approved: Option<&str>| {
                seen.lock().unwrap().push((role, t.backend));
                inner(t, a, role, granted, approved)
            },
        );
    });
    let id = approved_pipeline(&e, &s, "normal").await;
    e.claude.push([
        Turn::editing("first try", write_file),
        Turn::completed("fixed it\nFIXED F1"),
    ]);
    let gate = e.dir.path().join("go");
    let until = opened(&gate);
    let found = review_answer(&[("F1", "blocker", Some("out.txt"))]);
    e.codex.push([Turn::editing(&found, move |_| until())]);
    let _approved = s.approve(&id).await.unwrap();
    wait_for(async || e.codex.turns().len() == 1).await;
    assert!(s.sandbox_task(&id, "a risky request").await.unwrap());
    std::fs::write(&gate, "").unwrap();
    e.wait_status(&id, TaskStatus::Done).await;
    let sessions: Vec<Backend> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(role, _)| *role == AttemptRole::Implement)
        .map(|(_, backend)| *backend)
        .collect();
    assert_eq!(sessions, [Backend::Local, Backend::Sandbox]);
    let turns = e.claude.turns();
    let fix = turns.last().unwrap();
    assert!(
        fix.contains("A reviewer (gpt, another provider)") && fix.contains("sandbox"),
        "{fix}"
    );
    stop(&s).await;
}

/// #252: `gc` prunes finished tasks older than the window: their event logs always,
/// their worktree and branch once the work is merged; an unmerged worktree is kept and
/// said so. A dry run removes nothing; a task inside the window is left alone.
#[tokio::test(flavor = "multi_thread")]
async fn gc_prunes_finished_tasks_and_keeps_unmerged_work() {
    use openchef_engine::service::GcOptions;
    use std::sync::atomic::Ordering;
    let mut e = env().await;
    let (ahead, clock) = e.clocked().await;
    let s = e.service_deps(|d| d.engine.now = Some(Arc::clone(&clock)));
    e.claude.push([Turn::editing("done", write_file)]);
    let merged = s.run(e.run("Add out.txt")).await.unwrap();
    e.wait_status(&merged.id, TaskStatus::Done).await;
    s.merge(&merged.id).await.unwrap();
    e.claude.push([Turn::editing("done", write_other)]);
    let open = s.run(e.run("Add other.txt")).await.unwrap();
    e.wait_status(&open.id, TaskStatus::Done).await;
    let merged_wt = e.store.task(&merged.id).await.unwrap().worktree.unwrap();
    let open_wt = e.store.task(&open.id).await.unwrap().worktree.unwrap();
    let logs = |id: &TaskId| e.dir.path().join("sessions").join(id.as_str());
    assert!(merged_wt.exists() && open_wt.exists() && logs(&merged.id).exists());
    let gc = |dry_run| {
        s.gc(GcOptions {
            days: 30,
            keep_costs: 20,
            dry_run,
        })
    };
    assert!(
        gc(false).await.unwrap().tasks.is_empty(),
        "inside the window"
    );

    // A failed task's worktree holds work no commit has.
    e.claude.push([Turn {
        fail: Some(Failure::new(FailureKind::Crashed, "boom")),
        ..Turn::editing("", write_file)
    }]);
    let failed = s.run(e.run("Add out.txt again")).await.unwrap();
    let failed_wt = async || e.store.task(&failed.id).await.unwrap().worktree;
    wait_for(async || {
        failed_wt()
            .await
            .is_some_and(|w| w.join("out.txt").exists())
    })
    .await;
    let failed_wt = failed_wt().await.unwrap();
    std::fs::write(failed_wt.join("half.txt"), "half\n").unwrap();
    if !s.get(&failed.id).await.unwrap().task.status.is_terminal() {
        s.cancel(&failed.id).await.unwrap();
    }
    wait_for(async || s.get(&failed.id).await.unwrap().task.status.is_terminal()).await;

    ahead.store(31, Ordering::SeqCst);
    let dry = gc(true).await.unwrap();
    assert_eq!(dry.tasks.len(), 3);
    assert!(!dry.removed.contains(&failed_wt), "{dry:?}");
    assert!(dry.removed.contains(&merged_wt), "{dry:?}");
    assert!(
        merged_wt.exists() && logs(&merged.id).exists(),
        "a dry run removed"
    );
    let done = gc(false).await.unwrap();
    assert_eq!(done.removed, dry.removed);
    assert!(!merged_wt.exists(), "the merged worktree stays");
    assert!(!logs(&merged.id).exists() && !logs(&open.id).exists());
    assert!(open_wt.exists(), "unmerged work was removed");
    assert!(
        failed_wt.join("half.txt").exists(),
        "unfinished work was removed"
    );
    assert!(
        done.kept
            .iter()
            .any(|(id, why)| *id == open.id && why.contains("not merged")),
        "{:?}",
        done.kept
    );
    let branches = std::process::Command::new("git")
        .arg("-C")
        .arg(&e.repo)
        .args(["branch", "--list", "openchef/*"])
        .output()
        .unwrap();
    let branches = String::from_utf8_lossy(&branches.stdout);
    assert!(!branches.contains(merged.id.as_str()), "{branches}");
    assert!(branches.contains(open.id.as_str()), "{branches}");
    assert_eq!(
        s.report(&merged.id).await.unwrap().task,
        merged.id,
        "the report still works"
    );
    stop(&s).await;
}
