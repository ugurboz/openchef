//! Ported from `internal/cli/{tasks,daemon}_test.go`: the task and daemon commands
//! against an in-process daemon with a fake agent instead of real CLIs.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use openchef_cli::{Deps, StartDaemon, exit, run};
use openchef_config::{Detector, Paths};
use openchef_core::{Approval, ApprovalKind, ApprovalStatus, PermissionMode, Task, TaskId};
use openchef_daemon::quota::{Quota, Settings as QuotaSettings, quota_methods};
use openchef_daemon::{Options, Services, service_methods, test_start_methods};
use openchef_engine::service::{AskRequest, Deps as ServiceDeps, Service};
use openchef_engine::{Agent, Config, DynRuntime, Ordered, Runtimes};
use openchef_fake::{FakeRuntime, Turn};
use openchef_runtime::{
    ApprovalRequest, Approver, ApproverError, BoxFuture, Decision, EventBody, FailureKind,
    Question, SessionSpec, ToolCall,
};
use openchef_store::Store;
use serde_json::json;
use tokio_util::sync::CancellationToken;

/// Sends every request and question to the daemon's approval queue, like the
/// daemon's own approver does for whatever its evaluator cannot decide. As the
/// daemon's approver, it defers an unattended task's requests (all critical here) and
/// allows a deferred turn's approved request without asking (R7.2).
struct Queued {
    service: Arc<OnceLock<Service>>,
    task: TaskId,
    agent: String,
    unattended: bool,
    /// The approved request's tool and summary, during a deferred turn.
    granted: Option<(Option<String>, String)>,
}

impl Queued {
    fn ask(
        &self,
        req: AskRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<Approval, ApproverError>> {
        let service = self.service.get().cloned();
        Box::pin(async move {
            let service = service.ok_or_else(|| ApproverError("no service yet".into()))?;
            service
                .ask(req, &cancel)
                .await
                .map_err(|e| ApproverError(e.to_string()))
        })
    }

    fn request(&self, kind: ApprovalKind, summary: String) -> AskRequest {
        AskRequest {
            task: Some(self.task.clone()),
            conversation: None,
            agent: self.agent.clone(),
            kind,
            tool: None,
            summary,
            options: Vec::new(),
            raw: None,
            chef: false,
            undecided: None,
        }
    }
}

impl Approver for Queued {
    fn approve(
        &self,
        req: ApprovalRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<Decision, ApproverError>> {
        let mut ask = self.request(req.kind.into(), req.command.unwrap_or_default());
        ask.tool = Some(req.tool);
        if self.granted.as_ref() == Some(&(ask.tool.clone(), ask.summary.clone())) {
            return Box::pin(async { Ok(Decision::allow()) });
        }
        if self.unattended {
            let service = self.service.get().cloned();
            return Box::pin(async move {
                let service = service.ok_or_else(|| ApproverError("no service yet".into()))?;
                let d = openchef_core::Decision {
                    status: ApprovalStatus::Deferred,
                    answer: Some("critical while the user was away: network".into()),
                    decided_by: openchef_core::DecidedBy::Unattended,
                };
                service
                    .record(ask, d)
                    .await
                    .map_err(|e| ApproverError(e.to_string()))?;
                Ok(Decision::deny("deferred"))
            });
        }
        let asked = self.ask(ask, cancel);
        Box::pin(async move {
            let a = asked.await?;
            Ok(if a.status == ApprovalStatus::Allowed {
                Decision::allow()
            } else {
                Decision::deny(a.answer.unwrap_or_default())
            })
        })
    }

    fn answer(
        &self,
        q: Question,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<String, ApproverError>> {
        let mut ask = self.request(ApprovalKind::Question, q.text);
        ask.options = q.options;
        let asked = self.ask(ask, cancel);
        Box::pin(async move { Ok(asked.await?.answer.unwrap_or_default()) })
    }
}

/// The running daemon's quota monitor, for tests that feed it observations.
type QuotaSlot = Arc<Mutex<Option<Quota>>>;

/// A daemon thread: its shutdown token and the thread to join.
type Running = (CancellationToken, std::thread::JoinHandle<()>);

/// A repository, a home directory and a daemon that starts on demand, with a fake
/// agent instead of real CLIs.
struct CliEnv {
    dir: tempfile::TempDir,
    repo: PathBuf,
    claude: FakeRuntime,
    /// The reviewer's runtime, when the env has one.
    codex: Option<FakeRuntime>,
    deps: Deps,
    daemon: Arc<Mutex<Option<Running>>>,
    quota: QuotaSlot,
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

struct NoCli;

impl openchef_config::Runner for NoCli {
    fn run(
        &self,
        _: &Path,
        _: &[&str],
        _: Duration,
    ) -> Result<openchef_config::CommandOutput, String> {
        Err("no CLIs in tests".to_owned())
    }
}

fn no_detector() -> Detector {
    Detector::new(|_| None, NoCli, Duration::from_secs(1))
}

fn deps_for(home: &Path) -> Deps {
    Deps {
        detector: no_detector(),
        home: Some(home.to_path_buf()),
        interactive: false,
        start_daemon: None,
        cwd: None,
        mcp_stdio: None,
        sandbox: Some(std::sync::Arc::new(|| Ok("test sandbox".to_owned()))),
        awake: Some(std::sync::Arc::new(|| openchef_procs::AwakeCheck {
            available: true,
            mechanism: "test keep-awake".to_owned(),
            still_sleeps: vec!["closing the lid".to_owned()],
        })),
        probe_acp: false,
    }
}

fn spec(approver: Arc<dyn Approver>) -> SessionSpec {
    SessionSpec {
        dir: PathBuf::new(),
        model: None,
        effort: None,
        mode: PermissionMode::Manual,
        deny_rules: Vec::new(),
        ask_rules: Vec::new(),
        web_access: false,
        own_setup: None,
        env: Vec::new(),
        approver,
        ask_user: None,
        log_path: None,
        on_spawn: None,
        confine: None,
        read_dirs: Vec::new(),
    }
}

/// Serves `paths` with the fake agent until the token is cancelled.
/// The fakes and their agents: `opus` on claude implements; with `codex`, `gpt` on it
/// is the reviewer of another provider.
fn fleet(claude: FakeRuntime, codex: Option<FakeRuntime>) -> (Runtimes, Arc<Ordered>) {
    let mut runtimes: Runtimes = HashMap::new();
    runtimes.insert("claude".into(), Arc::new(claude) as Arc<dyn DynRuntime>);
    let mut agents = vec![Agent {
        name: "opus".into(),
        runtime: "claude".into(),
        model: None,
        pool: "claude-max".into(),
        effort: None,
    }];
    if let Some(codex) = codex {
        runtimes.insert("codex".into(), Arc::new(codex) as Arc<dyn DynRuntime>);
        agents.push(Agent {
            name: "gpt".into(),
            runtime: "codex".into(),
            model: None,
            pool: "chatgpt-plus".into(),
            effort: None,
        });
    }
    let router = Arc::new(Ordered {
        agents,
        cooldown: None,
    });
    (runtimes, router)
}

/// Sessions whose requests go to the service's approval queue, as the daemon's do.
fn queued_spec_for(late: &Arc<OnceLock<Service>>) -> openchef_engine::SpecFor {
    let late = Arc::clone(late);
    Arc::new(
        move |t: &Task,
              a: &Agent,
              _: openchef_core::AttemptRole,
              granted: Option<&openchef_store::Resume>,
              _: Option<&str>| {
            Ok(spec(Arc::new(Queued {
                service: Arc::clone(&late),
                task: t.id.clone(),
                agent: a.name.clone(),
                unattended: t.unattended,
                granted: granted.map(|g| (g.approval.tool.clone(), g.approval.summary.clone())),
            })))
        },
    )
}

/// A daemon over the fakes of [`fleet`].
fn start_daemon(
    paths: &Paths,
    claude: &FakeRuntime,
    codex: Option<&FakeRuntime>,
    quota_slot: &QuotaSlot,
) -> Running {
    let shutdown = CancellationToken::new();
    let (paths, claude, token) = (paths.clone(), claude.clone(), shutdown.clone());
    let codex = codex.cloned();
    let quota_slot = Arc::clone(quota_slot);
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let init_paths = paths.clone();
            let init: openchef_daemon::Init = Box::new(move |_tokens| {
                Box::pin(async move {
                    init_paths.ensure_dirs().map_err(|e| e.to_string())?;
                    let store = Store::open(&init_paths.state)
                        .await
                        .map_err(|e| e.to_string())?;
                    let (runtimes, router) = fleet(claude, codex);
                    let late: Arc<OnceLock<Service>> = Arc::new(OnceLock::new());
                    let spec_for = queued_spec_for(&late);
                    let mut cfg =
                        Config::new(store.clone(), runtimes, router, spec_for, &init_paths.home);
                    cfg.sleep = Some(Arc::new(|_| Box::pin(async {})));
                    // As the daemon does: verification finds its tools.
                    cfg.verify_env = openchef_engine::verify::minimal_env(std::env::vars_os(), &[]);
                    let service = Service::new(ServiceDeps {
                        engine: cfg,
                        event_dir: init_paths.sessions.clone(),
                        default_permissions: None,
                        on_fail: None,
                        approval_timeout: None,
                        chef_window: None,
                        notify: None,
                        tap: None,
                        sandbox_check: None,
                    })
                    .map_err(|e| e.to_string())?;
                    let _first = late.set(service.clone());
                    let _killed = service.start().await.map_err(|e| e.to_string())?;
                    let quota = Quota::start(QuotaSettings {
                        store: store.clone(),
                        probes: Vec::new(),
                        interval: Duration::from_hours(1),
                        clock: Arc::new(time::OffsetDateTime::now_utc),
                        budgets: std::collections::BTreeMap::new(),
                        pools: Vec::new(),
                        offset: time::UtcOffset::UTC,
                    })
                    .await?;
                    *quota_slot.lock().unwrap() = Some(quota.clone());
                    let stopping = service.clone();
                    let chat = openchef_daemon::Chat::new(service.clone());
                    let mut methods = test_start_methods(service.clone());
                    methods.extend(service_methods(service));
                    let turn = Arc::new(std::sync::atomic::AtomicBool::new(false));
                    let on_said = fake_chef(chat.clone(), store.clone(), Arc::clone(&turn));
                    methods.extend(openchef_daemon::chat_methods(chat, on_said));
                    methods.insert(
                        openchef_api::METHOD_CHEF_STATUS.to_owned(),
                        Arc::new(move |_, _, _| {
                            let works = turn.load(std::sync::atomic::Ordering::Relaxed);
                            let state = if works { "thinking" } else { "idle" };
                            Box::pin(async move {
                                Ok(json!({ "state": state, "turns": 0, "rotations": 0 }))
                            })
                        }),
                    );
                    methods.extend(quota_methods(quota.clone(), Arc::new(|_| None)));
                    Ok(Services {
                        methods,
                        on_stop: Some(Box::new(move || {
                            Box::pin(async move {
                                stopping
                                    .stop(Duration::from_secs(5))
                                    .await
                                    .map_err(|e| e.to_string())?;
                                quota.stop().await;
                                store.close().await.map_err(|e| e.to_string())
                            })
                        })),
                    })
                })
            });
            let options = Options {
                paths,
                version: "test".into(),
                methods: HashMap::new(),
                on_stop: None,
                init: Some(init),
                shutdown: token,
            };
            openchef_daemon::run(options).await.unwrap();
        });
    });
    (shutdown, thread)
}

/// Chef asks the user for one of its own commands, and answers once they allowed it.
async fn answer_after_a_request(
    chat: &openchef_daemon::Chat,
    store: &Store,
    conversation: i64,
    text: &str,
) {
    let asked = store
        .create_approval(openchef_store::NewApproval {
            task_id: None,
            conversation: Some(conversation),
            agent: "Chef".into(),
            kind: ApprovalKind::Command,
            tool: Some("Bash".into()),
            summary: "make demo".into(),
            options: Vec::new(),
            request: None,
            expires_at: None,
            chef: false,
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let yes = openchef_core::Decision {
        status: ApprovalStatus::Allowed,
        answer: None,
        decided_by: openchef_core::DecidedBy::User,
    };
    store.decide_approval(asked.id, yes).await.unwrap();
    chat.chef_said(conversation, text, Vec::new(), Vec::new(), None)
        .await
        .unwrap();
}

/// Chef for these tests: answers every message in its conversation, as `say` would.
/// `turn` is on while it still works after its first message.
fn fake_chef(
    chat: openchef_daemon::Chat,
    store: Store,
    turn: Arc<std::sync::atomic::AtomicBool>,
) -> openchef_daemon::OnSaid {
    Arc::new(move |said| {
        let (chat, store) = (chat.clone(), store.clone());
        let turn = Arc::clone(&turn);
        Box::pin(async move {
            let text = format!("chef heard: {}", said.text);
            if said.text.starts_with("may I") {
                drop(tokio::spawn(async move {
                    answer_after_a_request(&chat, &store, said.conversation, &text).await;
                }));
                return;
            }
            if said.text.starts_with("take over") {
                // Once the client watches, as in life: a session fails first.
                drop(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    chat.line(said.conversation, "gpt took over as Chef.", true)
                        .await
                        .unwrap();
                    chat.chef_said(said.conversation, &text, Vec::new(), Vec::new(), None)
                        .await
                        .unwrap();
                }));
                return;
            }
            if let Some(dir) = said.text.strip_prefix("move to ") {
                // Chef moves the work to another project (D-089) and answers there.
                let dir = PathBuf::from(dir);
                turn.store(true, std::sync::atomic::Ordering::Relaxed);
                drop(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let (_, there) = chat.moved(said.conversation, &dir).await.unwrap();
                    let to = there.unwrap().conversation;
                    chat.chef_said(to, &text, Vec::new(), Vec::new(), None)
                        .await
                        .unwrap();
                    turn.store(false, std::sync::atomic::Ordering::Relaxed);
                }));
                return;
            }
            let more = said.text.starts_with("look closely");
            turn.store(more, std::sync::atomic::Ordering::Relaxed);
            chat.chef_said(said.conversation, &text, Vec::new(), Vec::new(), None)
                .await
                .unwrap();
            if more {
                drop(tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    chat.chef_said(said.conversation, "it holds", Vec::new(), Vec::new(), None)
                        .await
                        .unwrap();
                    turn.store(false, std::sync::atomic::Ordering::Relaxed);
                }));
            }
        })
    })
}

/// Waits until the daemon accepts a connection. The socket file alone is not enough:
/// it exists from `bind`, but connections are refused until `listen` (seen on Linux CI).
/// Called from inside the CLI's runtime, so the dialling runs on a thread of its own.
fn wait_for_socket(paths: &Paths) {
    let socket = paths.socket.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rt.block_on(openchef_api::Client::dial(&socket, "test")) {
                Ok(c) => {
                    c.close();
                    return;
                }
                Err(e) => assert!(Instant::now() < deadline, "daemon did not start: {e}"),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })
    .join()
    .unwrap();
}

impl CliEnv {
    fn new() -> Self {
        Self::build(false)
    }

    /// An env whose daemon also has a reviewer of another provider.
    fn with_reviewer() -> Self {
        Self::build(true)
    }

    fn build(reviewer: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("h");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        for args in [
            &["init", "--quiet", "--initial-branch=main"][..],
            &["config", "user.name", "Test"],
            &["config", "user.email", "t@example.com"],
            // Windows runners set core.autocrlf=true globally; the tests compare
            // file contents byte for byte after git rewrites them.
            &["config", "core.autocrlf", "false"],
            &["commit", "--quiet", "--allow-empty", "-m", "initial"],
        ] {
            git(&repo, args);
        }
        let claude = FakeRuntime::new("claude", []);
        let codex = reviewer.then(|| FakeRuntime::new("codex", []));
        let daemon: Arc<Mutex<Option<Running>>> = Arc::new(Mutex::new(None));
        let quota: QuotaSlot = Arc::new(Mutex::new(None));
        let start: StartDaemon = {
            let (daemon, claude, codex, quota) = (
                Arc::clone(&daemon),
                claude.clone(),
                codex.clone(),
                Arc::clone(&quota),
            );
            Arc::new(move |paths: &Paths| {
                let mut d = daemon.lock().unwrap();
                if d.is_none() {
                    *d = Some(start_daemon(paths, &claude, codex.as_ref(), &quota));
                    wait_for_socket(paths);
                }
                Ok(())
            })
        };
        let mut deps = deps_for(&home);
        deps.start_daemon = Some(start);
        deps.cwd = Some(repo.clone());
        Self {
            dir,
            repo,
            claude,
            codex,
            deps,
            daemon,
            quota,
        }
    }

    fn cli(&self, args: &[&str]) -> (i32, String, String) {
        cli_with(&self.deps, args)
    }

    /// Starts a task the way `openchef run` and `openchef pipeline` did before D-080
    /// (`args[0]` is `run` or `pipeline`), over the test daemon's `test/start`, then
    /// follows it with `openchef logs -f` unless `--detach`; a pipeline that waits for
    /// approval also prints its plan. `-q` is accepted and ignored.
    fn start(&self, args: &[&str]) -> (i32, String, String) {
        let (kind, mut rest) = args.split_first().unwrap();
        let mut p = openchef_api::StartParams {
            dir: self.repo.to_string_lossy().into_owned(),
            pipeline: *kind == "pipeline",
            ..openchef_api::StartParams::default()
        };
        let mut detach = false;
        let mut prompt = Vec::new();
        while let Some((arg, tail)) = rest.split_first() {
            rest = tail;
            let mut value = || {
                let (v, tail) = rest.split_first().unwrap();
                rest = tail;
                Some((*v).to_owned())
            };
            match *arg {
                "-q" | "--quiet" => {}
                "--detach" => detach = true,
                "--unattended" => p.unattended = true,
                "--sandbox" => p.sandbox = true,
                "--yes" => p.yes = true,
                "--mode" => p.mode = value(),
                "--importance" => p.importance = value(),
                "--agent" => p.agent = value(),
                "--verify" => p.verify = value(),
                "--permission-mode" => p.permission_mode = value(),
                word => prompt.push(word),
            }
        }
        p.prompt = prompt.join(" ");
        let paths = Paths::in_home(self.deps.home.as_ref().unwrap()).unwrap();
        (self.deps.start_daemon.clone().unwrap())(&paths).unwrap();
        let started = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let c = openchef_api::Client::dial(&paths.socket, "test")
                    .await
                    .unwrap();
                let t = c
                    .call::<openchef_api::TaskWire>(openchef_api::METHOD_TEST_START, &p)
                    .await;
                c.close();
                t
            });
        let t = match started {
            Ok(t) => t,
            Err(e) => {
                let why = openchef_api::friendly(&e);
                return (exit::FAILURE, String::new(), format!("error: {why}\n"));
            }
        };
        if detach {
            let out = format!(
                "task {} started; follow it with: openchef logs {} -f\n",
                t.id, t.id
            );
            return (exit::OK, out, String::new());
        }
        if p.yes {
            // `--yes` approves the plan once it is stored: follow from after that.
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline
                && matches!(
                    self.status_of(&t.id).as_str(),
                    "planning" | "awaiting_approval"
                )
            {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let (code, logs, err) = self.cli(&["logs", &t.id, "-f"]);
        let mut out = format!("task {} on branch openchef/{}\n{logs}", t.id, t.id);
        if p.pipeline && self.status_of(&t.id) == "awaiting_approval" {
            out.push_str(&self.cli(&["plan", &t.id]).1);
        }
        (code, out, err)
    }

    /// Task `id`'s status, as `status --json` shows it.
    fn status_of(&self, id: &str) -> String {
        let (_, out, _) = self.cli(&["status", id, "--json"]);
        let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
        doc["task"]["status"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }
}

impl Drop for CliEnv {
    fn drop(&mut self) {
        let running = self.daemon.lock().ok().and_then(|mut d| d.take());
        if let Some((token, thread)) = running {
            token.cancel();
            thread.join().unwrap();
        }
    }
}

fn cli_with(deps: &Deps, args: &[&str]) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(
        std::iter::once("openchef").chain(args.iter().copied()),
        &mut out,
        &mut err,
        deps,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn task_id_from(out: &str) -> String {
    let f: Vec<&str> = out.split_whitespace().collect();
    assert!(f.len() >= 2 && f[0] == "task", "no task id in {out:?}");
    f[1].to_owned()
}

#[test]
fn a_task_streams_live_and_finishes() {
    let e = CliEnv::new();
    e.claude.push([Turn {
        events: vec![
            EventBody::Text("Adding the file.\n".into()),
            EventBody::ToolCall(ToolCall {
                id: "c1".into(),
                name: "Bash".into(),
                input: json!({"command": "cargo test"}),
                signature: String::new(),
            }),
        ],
        edit: Some(Box::new(|dir: &Path| {
            std::fs::write(dir.join("out.txt"), "x").map_err(|e| e.to_string())
        })),
        ..Turn::default()
    }]);
    let (code, out, err) = e.start(&["run", "add", "out.txt"]);
    assert_eq!(code, exit::OK, "run: {err}\n{out}");
    for want in [
        "task ",
        "▸ Step 1: add out.txt",
        "  agent claude",
        "  Adding the file.",
        "● Bash  cargo test",
        "✓ step 1 done",
        "✔ done",
    ] {
        assert!(out.contains(want), "output lacks {want:?}:\n{out}");
    }
    let id = task_id_from(&out);

    let (code, list, _) = e.cli(&["status", "--all"]);
    assert!(
        code == exit::OK && list.contains(&id) && list.contains("done"),
        "status --all:\n{list}"
    );
    let (code, detail, _) = e.cli(&["status", &id]);
    assert!(
        code == exit::OK && detail.contains("step 1  verified") && detail.contains("attempt"),
        "status <task>:\n{detail}"
    );
    let (code, logs, _) = e.cli(&["logs", &id]);
    assert!(
        code == exit::OK && logs.contains("✓ step 1 done") && logs.contains("● Bash  cargo test"),
        "logs:\n{logs}"
    );
    let (code, json_logs, _) = e.cli(&["logs", &id, "--json"]);
    assert!(
        code == exit::OK && json_logs.contains(r#""kind":"step_started""#),
        "logs --json:\n{json_logs}"
    );
    let (code, active, _) = e.cli(&["status"]);
    assert!(
        code == exit::OK && active.contains("no active tasks"),
        "status:\n{active}"
    );
    assert!(e.repo.exists());
}

#[test]
fn a_failed_task_follows_with_a_non_zero_exit() {
    let e = CliEnv::new();
    e.claude
        .push([Turn::failing(FailureKind::Auth, "token expired")]);
    let (code, out, err) = e.start(&["run", "-q", "anything"]);
    assert_eq!(code, exit::FAILURE, "failing run: {err}\n{out}");
    assert!(out.contains("! needs attention"), "{out}");
}

#[test]
fn detach_then_cancel() {
    let e = CliEnv::new();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let (code, out, err) = e.start(&["run", "--detach", "hang"]);
    assert!(
        code == exit::OK && out.contains("started; follow it with: openchef logs"),
        "detach: {err}\n{out}"
    );
    let id = task_id_from(&out);
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.claude.turns().is_empty() {
        assert!(Instant::now() < deadline, "the agent never got the turn");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (code, out, err) = e.cli(&["cancel", &id]);
    assert!(
        code == exit::OK && out.contains("cancelled"),
        "cancel: {err}\n{out}"
    );
    let (code, _, err) = e.cli(&["cancel", &id]);
    assert!(
        code == exit::FAILURE && err.contains("already cancelled"),
        "second cancel: {err}"
    );
    let (code, out, _) = e.cli(&["status", "nonsense!"]);
    assert_eq!(code, exit::FAILURE, "bad id accepted: {out}");
    let (code, out, err) = e.cli(&["retry", &id]);
    assert!(
        code == exit::FAILURE && err.contains("can be retried"),
        "retry of a cancelled task: {err}\n{out}"
    );
}

/// D-044: an unattended task says so in `status`; what was deferred for it is listed by
/// `openchef deferred` and closed with `deferred reject`.
#[test]
fn deferred_lists_and_rejects() {
    let e = CliEnv::new();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let (code, out, err) = e.start(&["run", "--detach", "--unattended", "hang"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let id = task_id_from(&out);
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.claude.turns().is_empty() {
        assert!(Instant::now() < deadline, "the agent never got the turn");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (_, detail, _) = e.cli(&["status", &id]);
    assert!(detail.contains(", unattended)"), "{detail}");
    let (code, out, _) = e.cli(&["deferred"]);
    assert!(
        code == exit::OK && out.contains("nothing was deferred"),
        "{out}"
    );

    // As the daemon's approver records a critical request while the user is away.
    let paths = Paths::in_home(&e.dir.path().join("h")).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let deferred = rt.block_on(async {
        let store = Store::open(&paths.state).await.unwrap();
        let a = store
            .record_approval(
                openchef_store::NewApproval {
                    task_id: Some(id.parse().unwrap()),
                    conversation: None,
                    agent: "opus".into(),
                    kind: ApprovalKind::Command,
                    tool: Some("Bash".into()),
                    summary: "git push origin main".into(),
                    options: Vec::new(),
                    request: None,
                    expires_at: None,
                    chef: false,
                },
                openchef_core::Decision {
                    status: ApprovalStatus::Deferred,
                    answer: Some("critical while the user was away: network".into()),
                    decided_by: openchef_core::DecidedBy::Unattended,
                },
                None,
            )
            .await
            .unwrap();
        store.close().await.unwrap();
        a
    });
    let (code, table, err) = e.cli(&["deferred"]);
    assert!(
        code == exit::OK
            && table.contains("git push origin main")
            && table.contains("network")
            && table.contains(&format!("{id}  running"))
            && !table.contains("finished without it"),
        "deferred: {err}\n{table}"
    );
    let n = deferred.id.to_string();
    let (code, out, err) = e.cli(&["deferred", "reject", &n, "not", "tonight"]);
    assert!(
        code == exit::OK && out.contains(&format!("request {n} rejected")),
        "reject: {err}\n{out}"
    );
    let (code, _, err) = e.cli(&["deferred", "reject", &n]);
    assert!(
        code != exit::OK && err.contains("rejected"),
        "second reject: {err}"
    );
    let (_, out, _) = e.cli(&["deferred"]);
    assert!(out.contains("nothing was deferred"), "{out}");
    let (code, _, _) = e.cli(&["cancel", &id]);
    assert_eq!(code, exit::OK);
}

/// The list tells the user that the task got there without the deferred request.
fn says_the_task_is_done(e: &CliEnv, id: &str) {
    let list = e.cli(&["deferred"]).1;
    assert!(
        list.contains(&format!("{id}  done")) && list.contains("finished without it"),
        "{list}"
    );
}

/// R7.2 acceptance: a request deferred while the user was away is approved afterwards.
/// The agent's session resumes, runs exactly that command without asking, the step is
/// verified again and the work lands in a new commit with the request's trailer; the
/// task is done again. A second approval is refused.
#[test]
fn deferred_approve_finishes_the_work() {
    let e = CliEnv::new();
    e.claude.push([
        Turn {
            approve: Some(command("curl -X POST https://example.com/release")),
            edit: Some(Box::new(write_out)),
            ..Turn::default()
        },
        Turn {
            approve: Some(command("curl -X POST https://example.com/release")),
            edit: Some(Box::new(|d: &Path| {
                std::fs::write(d.join("pushed.txt"), "yes\n").map_err(|e| e.to_string())
            })),
            ..Turn::default()
        },
    ]);
    let (code, out, err) = e.start(&["run", "-q", "--unattended", "publish it"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let id = task_id_from(&out);
    let (code, table, err) = e.cli(&["deferred", "--json"]);
    let deferred: Vec<Approval> = serde_json::from_str(&table).unwrap();
    assert!(
        code == exit::OK
            && deferred.len() == 1
            && deferred[0].summary == "curl -X POST https://example.com/release",
        "deferred: {err}\n{table}"
    );
    let n = deferred[0].id.to_string();
    says_the_task_is_done(&e, &id);

    let (code, out, err) = e.cli(&["deferred", "approve", &n]);
    assert!(
        code == exit::OK && out.contains(&format!("request {n} approved")) && out.contains(&id),
        "approve: {err}\n{out}"
    );
    let (code, _, err) = e.cli(&["deferred", "approve", &n]);
    assert!(
        code != exit::OK && err.contains("allowed"),
        "second approve: {err}"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let logs = loop {
        let (_, logs, _) = e.cli(&["logs", &id]);
        if logs.contains(&format!("deferred request {n} done")) {
            break logs;
        }
        assert!(
            Instant::now() < deadline,
            "the deferred turn never finished:\n{logs}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        logs.contains(&format!(
            "▸ Deferred request {n}: curl -X POST https://example.com/release (opus, resumed session)"
        )),
        "logs:\n{logs}"
    );
    let (code, detail, _) = e.cli(&["status", &id]);
    assert!(code == exit::OK && detail.contains("done"), "{detail}");

    let d = e.claude.decisions();
    assert!(
        d.len() == 2 && !d[0].allow && d[1].allow,
        "deferred, then allowed without asking: {d:?}"
    );
    let calls = e.claude.calls();
    let resumed = calls
        .iter()
        .find(|c| c.kind == openchef_fake::CallKind::Resume)
        .expect("the session was resumed");
    assert_eq!(resumed.session, calls[0].session, "the session that asked");
    let turns = e.claude.turns();
    assert!(
        turns.len() == 2
            && turns[1].starts_with(
                "The user approved: curl -X POST https://example.com/release. Complete the part you deferred"
            ),
        "{turns:?}"
    );
    let (code, _, err) = e.cli(&["merge", &id]);
    assert_eq!(code, exit::OK, "{err}");
    // The deferred turn's commit stays on the task's branch; the user's branch gets
    // the task's squashed commit (D-078).
    let log = |rev: &str| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&e.repo)
            .args(["log", "-1", "--format=%B", rev])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let branch = log(&format!("openchef/{id}"));
    assert!(
        branch.contains(&format!("Deferred-Approval: {n}")),
        "{branch}"
    );
    let head = log("HEAD");
    assert!(head.contains(&format!("OpenChef-Task: {id}")), "{head}");
    assert!(
        e.repo.join("pushed.txt").exists() && !e.repo.join("out.txt").exists(),
        "the deferred turn's work only: the refused turn wrote nothing"
    );
}

#[test]
fn commands_without_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let deps = deps_for(&dir.path().join("h"));
    let (code, _, err) = cli_with(&deps, &["status"]);
    assert!(
        code == exit::FAILURE && err.starts_with("error: the OpenChef daemon is not running"),
        "status without daemon: {err}"
    );
}

/// A command with a task that does not exist says so, without the transport's words.
#[test]
fn a_wrong_task_is_named_plainly() {
    let e = CliEnv::new();
    let paths = Paths::in_home(e.deps.home.as_ref().unwrap()).unwrap();
    (e.deps.start_daemon.clone().unwrap())(&paths).unwrap();
    for command in [
        "status", "undo", "diff", "report", "logs", "cancel", "retry", "merge", "plan",
    ] {
        for id in ["nope", "aaaaaaaaaa"] {
            let (code, _, err) = e.cli(&[command, id]);
            assert_eq!(code, exit::FAILURE, "{command} {id}");
            assert_eq!(err, format!("error: no such task {id}\n"), "{command} {id}");
        }
    }
}

#[test]
fn daemon_status_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let deps = deps_for(&home);
    let paths = Paths::in_home(&home).unwrap();

    let (code, out, _) = cli_with(&deps, &["daemon", "status"]);
    assert!(
        code == exit::NOT_RUNNING && out.contains("not running"),
        "status without daemon: {out}"
    );
    let (code, out, _) = cli_with(&deps, &["daemon", "stop"]);
    assert!(
        code == exit::OK && out.contains("not running"),
        "stop without daemon: {out}"
    );

    let (_token, thread) = start_daemon(
        &paths,
        &FakeRuntime::new("claude", []),
        None,
        &QuotaSlot::default(),
    );
    wait_for_socket(&paths);
    let (code, out, err) = cli_with(&deps, &["daemon", "status"]);
    assert!(
        code == exit::OK
            && out.contains("daemon running (pid")
            && out.contains(&*paths.socket.to_string_lossy()),
        "status: {err}\n{out}"
    );
    let (code, out, _) = cli_with(&deps, &["daemon", "status", "--json"]);
    assert!(
        code == exit::OK && out.contains(r#""daemonVersion": "test""#),
        "status --json: {out}"
    );
    let (code, out, _) = cli_with(&deps, &["daemon", "start"]);
    assert!(
        code == exit::OK && out.contains("already running"),
        "start: {out}"
    );
    let (code, out, err) = cli_with(&deps, &["daemon", "stop"]);
    assert!(
        code == exit::OK && out.contains("daemon stopped"),
        "stop: {err}\n{out}"
    );
    thread.join().unwrap(); // the daemon ended by itself
}

/// #137: a daemon that answers but wrote no user token is named as an older OpenChef,
/// with the way out; `daemon stop` then never signals a process it must not.
#[test]
fn a_daemon_without_a_token_is_named_as_older() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let deps = deps_for(&home);
    let paths = Paths::in_home(&home).unwrap();
    let (shutdown, thread) = start_daemon(
        &paths,
        &FakeRuntime::new("claude", []),
        None,
        &QuotaSlot::default(),
    );
    wait_for_socket(&paths);
    std::fs::remove_file(&paths.token).unwrap();
    let (code, _, err) = cli_with(&deps, &["daemon", "status"]);
    assert!(
        code != exit::OK
            && err.contains("from an older OpenChef")
            && err.contains("openchef daemon stop"),
        "status: {err}"
    );
    // This daemon wants a token and runs in the test's own process: stop refuses
    // rather than signal it.
    let (code, _, err) = cli_with(&deps, &["daemon", "stop"]);
    assert!(
        code != exit::OK && err.contains("from an older OpenChef"),
        "stop: {err}"
    );
    shutdown.cancel();
    thread.join().unwrap();
}

/// #704: a daemon of another protocol version says to run `daemon stop`, and `daemon
/// stop` takes it too: it signals the lock's holder. This one runs in the test's own
/// process, so stop says that instead of the same error again.
#[cfg(unix)]
#[test]
fn stop_takes_a_daemon_of_another_version() {
    use std::io::{BufRead as _, BufReader, Write as _};
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let deps = deps_for(&home);
    let paths = Paths::in_home(&home).unwrap();
    paths.ensure_dirs().unwrap();
    let _lock = openchef_daemon::Lock::acquire(&paths.lock).unwrap();
    std::fs::write(&paths.token, "t").unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&paths.socket).unwrap();
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&conn).read_line(&mut line).is_err() {
                continue;
            }
            let id = serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .and_then(|v| v.get("id").cloned());
            let reply = json!({"jsonrpc": "2.0", "id": id, "error": {
                "code": openchef_api::CODE_VERSION_MISMATCH,
                "message": "daemon speaks openchef.v0, client openchef.v1"}});
            drop(writeln!(conn, "{reply}"));
        }
    });
    let (code, _, err) = cli_with(&deps, &["daemon", "stop"]);
    assert!(
        code != exit::OK && err.contains("versions differ") && err.contains("not signalled"),
        "stop: {err}"
    );
}

/// #194: a token this client cannot read (as for an agent in the sandbox) is refused,
/// and `daemon stop` keeps that error instead of stopping the daemon another way.
#[cfg(unix)]
#[test]
fn stop_with_an_unreadable_token_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("h");
    let deps = deps_for(&home);
    let paths = Paths::in_home(&home).unwrap();
    let (shutdown, thread) = start_daemon(
        &paths,
        &FakeRuntime::new("claude", []),
        None,
        &QuotaSlot::default(),
    );
    wait_for_socket(&paths);
    let mode = |m: u32| {
        std::fs::set_permissions(&paths.token, std::fs::Permissions::from_mode(m)).unwrap();
    };
    mode(0o000);
    // root reads any file: there is nothing to refuse then.
    if std::fs::read(&paths.token).is_err() {
        let (code, _, err) = cli_with(&deps, &["daemon", "stop"]);
        assert!(
            code != exit::OK
                && err.contains("cannot read the daemon token")
                && !err.contains("signal"),
            "stop: {err}"
        );
    }
    mode(0o600);
    let (code, out, err) = cli_with(&deps, &["daemon", "status"]);
    assert_eq!(code, exit::OK, "the daemon still answers: {out}{err}");
    shutdown.cancel();
    thread.join().unwrap();
}

impl CliEnv {
    /// Polls `openchef approvals --json` until one request waits and returns it.
    fn wait_pending(&self) -> Approval {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (code, out, err) = self.cli(&["approvals", "--json"]);
            if code == exit::OK
                && let Ok(mut pending) = serde_json::from_str::<Vec<Approval>>(&out)
                && pending.len() == 1
            {
                return pending.remove(0);
            }
            assert!(
                Instant::now() < deadline,
                "no pending request: {err}\n{out}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn write_out(dir: &Path) -> Result<(), String> {
    std::fs::write(dir.join("out.txt"), "x").map_err(|e| e.to_string())
}

fn command(cmd: &str) -> ApprovalRequest {
    ApprovalRequest {
        session: openchef_runtime::SessionRef {
            runtime: "claude".into(),
            id: String::new(),
        },
        kind: openchef_runtime::RequestKind::Command,
        tool: "Bash".into(),
        command: Some(cmd.into()),
        paths: Vec::new(),
        description: String::new(),
        input: serde_json::Value::Null,
        raw: serde_json::Value::Null,
    }
}

/// The R4.2 acceptance round trip: an agent's request reaches the user through the
/// daemon, is listed, answered from another command, and the agent goes on.
#[test]
fn approval_round_trip() {
    let e = CliEnv::new();
    e.claude.push([Turn {
        approve: Some(command("make test")),
        edit: Some(Box::new(write_out)),
        ..Turn::default()
    }]);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| e.start(&["run", "build", "it"]));
        let p = e.wait_pending();
        assert_eq!(
            (p.tool.as_deref(), p.summary.as_str(), p.agent.as_str()),
            (Some("Bash"), "make test", "opus"),
            "pending {p:?}"
        );
        let (code, table, err) = e.cli(&["approvals"]);
        assert!(
            code == exit::OK && table.contains("Bash: make test") && table.contains("pending"),
            "approvals: {err}\n{table}"
        );
        let id = p.id.to_string();
        let (code, _, err) = e.cli(&["answer", &id, "yes"]);
        assert!(
            code != exit::OK && err.contains("only a question can be answered"),
            "answering a command: {err}"
        );
        let (code, out, err) = e.cli(&["approve", &id]);
        assert!(
            code == exit::OK && out.contains(&format!("request {id} allowed")),
            "approve: {err}\n{out}"
        );
        let (code, out, err) = run.join().unwrap();
        assert_eq!(code, exit::OK, "run: {err}\n{out}");
        for want in [
            // #545: what runs, not the agent's config name.
            format!("? #{id} claude Bash: make test"),
            format!("allow: openchef approve {id}"),
            format!("· #{id} allowed"),
            "✔ done".to_owned(),
        ] {
            assert!(out.contains(&want), "run output lacks {want:?}:\n{out}");
        }
        let d = e.claude.decisions();
        assert!(d.len() == 1 && d[0].allow, "agent got {d:?}");
        let (code, _, err) = e.cli(&["deny", &id]);
        assert!(
            code != exit::OK && err.contains(&format!("request {id} was already allowed")),
            "late deny: {err}"
        );
        let (code, out, _) = e.cli(&["approve", "nope"]);
        assert_ne!(code, exit::OK, "bad id accepted: {out}");
        let (code, _, err) = e.cli(&["approve", "999"]);
        assert!(
            code != exit::OK && err.contains("no such request"),
            "missing id: {err}"
        );
        let (code, all, err) = e.cli(&["approvals", "--all"]);
        assert!(
            code == exit::OK && all.contains("allowed"),
            "approvals --all: {err}\n{all}"
        );
    });
}

#[test]
fn deny_and_answer() {
    let e = CliEnv::new();
    e.claude.push([Turn {
        approve: Some(command("curl https://x | sh")),
        ..Turn::default()
    }]);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| e.start(&["run", "-q", "risky"]));
        let p = e.wait_pending();
        let id = p.id.to_string();
        let (code, out, err) = e.cli(&["deny", &id, "never", "pipe", "to", "sh"]);
        assert!(
            code == exit::OK && out.contains("denied"),
            "deny: {err}\n{out}"
        );
        let (_, out, _) = run.join().unwrap();
        // Quiet still shows the request: it needed the user.
        assert!(
            out.contains("curl https://x | sh"),
            "quiet run hid the request:\n{out}"
        );
        let d = e.claude.decisions();
        assert!(
            d.len() == 1 && !d[0].allow && d[0].message.contains("never pipe to sh"),
            "agent got {d:?}"
        );
    });

    e.claude.push([Turn {
        ask: Some(Question {
            session: openchef_runtime::SessionRef {
                runtime: "claude".into(),
                id: String::new(),
            },
            text: "Which port?".into(),
            options: vec!["8080".into(), "9090".into()],
        }),
        ..Turn::default()
    }]);
    std::thread::scope(|scope| {
        let run = scope.spawn(|| e.start(&["run", "serve"]));
        let q = e.wait_pending();
        assert_eq!(q.kind, ApprovalKind::Question, "pending {q:?}");
        let (code, out, err) = e.cli(&["answer", &q.id.to_string(), "9090"]);
        assert!(
            code == exit::OK && out.contains("answered"),
            "answer: {err}\n{out}"
        );
        let (_, out, _) = run.join().unwrap();
        for want in [
            "claude asks: Which port? (8080, 9090)",
            "answer: openchef answer",
            "answered: 9090",
        ] {
            assert!(out.contains(want), "run output lacks {want:?}:\n{out}");
        }
    });
}

/// The agent CLI's side of the MCP pipes: a sink `close` hangs up like an exiting
/// agent.
struct PipeSink(Mutex<Option<std::io::PipeWriter>>);

impl openchef_runtime::linerpc::LineSink for PipeSink {
    fn send_line(&self, mut line: Vec<u8>) -> BoxFuture<'static, std::io::Result<()>> {
        use std::io::Write as _;
        line.push(b'\n');
        let r = match self.0.lock().unwrap().as_mut() {
            Some(w) => w.write_all(&line),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        Box::pin(async move { r })
    }
}

/// An agent's `ask_user` call travels MCP server → daemon queue → `openchef answer`
/// and the answer comes back as the tool result (D-024 acceptance).
#[test]
fn ask_user_through_the_daemon() {
    use openchef_runtime::linerpc::{self, Peer};

    let e = CliEnv::new();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let (code, out, err) = e.start(&["run", "--detach", "work"]);
    assert_eq!(code, exit::OK, "run: {err}\n{out}");
    let id = task_id_from(&out);

    // The agent's CLI side: pipes to an in-process `openchef mcp ask-user`.
    let (server_in, to_server) = std::io::pipe().unwrap();
    let (from_server, server_out) = std::io::pipe().unwrap();
    let stdio = Mutex::new(Some((server_in, server_out)));
    let mut deps = deps_for(e.deps.home.as_ref().unwrap());
    deps.mcp_stdio = Some(Arc::new(move || {
        let (r, w) = stdio.lock().unwrap().take().unwrap();
        (
            Box::new(r) as Box<dyn std::io::Read + Send>,
            Box::new(w) as Box<dyn std::io::Write + Send>,
        )
    }));
    std::thread::scope(|scope| {
        let served = scope.spawn(|| {
            cli_with(
                &deps,
                &["mcp", "ask-user", "--task", &id, "--agent", "opus"],
            )
        });
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let sink = Arc::new(PipeSink(Mutex::new(Some(to_server))));
        let agent = rt.block_on(async {
            let (agent, _notes) = Peer::new(
                from_server,
                Arc::clone(&sink) as Arc<dyn linerpc::LineSink>,
                linerpc::Options::default(),
            );
            let cancel = CancellationToken::new();
            agent
                .call_value(
                    "initialize",
                    json!({"protocolVersion": "2025-06-18"}),
                    &cancel,
                )
                .await
                .unwrap();
            agent
        });
        let call = rt.spawn(async move {
            agent
                .call_value(
                    "tools/call",
                    json!({"name": "ask_user",
                           "arguments": {"question": "Which port?", "options": ["8080", "9090"]}}),
                    &CancellationToken::new(),
                )
                .await
        });
        let p = e.wait_pending();
        assert_eq!(
            (p.summary.as_str(), p.agent.as_str(), p.on().as_str()),
            ("Which port?", "opus", id.as_str()),
            "pending {p:?}"
        );
        assert_eq!(p.options, ["8080", "9090"]);
        let (code, out, err) = e.cli(&["answer", &p.id.to_string(), "9090"]);
        assert_eq!(code, exit::OK, "answer: {err}\n{out}");
        let r = rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(10), call).await })
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(r["content"][0]["text"], "9090", "tool result {r}");
        drop(sink.0.lock().unwrap().take()); // the agent exits: the server ends
        let (code, out, err) = served.join().unwrap();
        assert_eq!(code, exit::OK, "server: {err}\n{out}");
    });
    let (code, out, err) = e.cli(&["cancel", &id]);
    assert_eq!(code, exit::OK, "cancel: {err}\n{out}");
}

/// D-044: on an unattended task, an `ask_user` call through the MCP server (Claude's
/// and Codex's MCP path, not only Codex's native questions) is answered "away" at
/// once, recorded as answered by `unattended`, and never waits in the queue.
#[test]
fn ask_user_on_an_unattended_task_is_answered_away() {
    use openchef_runtime::linerpc::{self, Peer};

    let e = CliEnv::new();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let (code, out, err) = e.start(&["run", "--detach", "--unattended", "work"]);
    assert_eq!(code, exit::OK, "run: {err}\n{out}");
    let id = task_id_from(&out);
    let deadline = Instant::now() + Duration::from_secs(10);
    while e.claude.turns().is_empty() {
        assert!(Instant::now() < deadline, "the agent never got the turn");
        std::thread::sleep(Duration::from_millis(10));
    }

    let (server_in, to_server) = std::io::pipe().unwrap();
    let (from_server, server_out) = std::io::pipe().unwrap();
    let stdio = Mutex::new(Some((server_in, server_out)));
    let mut deps = deps_for(e.deps.home.as_ref().unwrap());
    deps.mcp_stdio = Some(Arc::new(move || {
        let (r, w) = stdio.lock().unwrap().take().unwrap();
        (
            Box::new(r) as Box<dyn std::io::Read + Send>,
            Box::new(w) as Box<dyn std::io::Write + Send>,
        )
    }));
    std::thread::scope(|scope| {
        let served = scope.spawn(|| {
            cli_with(
                &deps,
                &["mcp", "ask-user", "--task", &id, "--agent", "opus"],
            )
        });
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let sink = Arc::new(PipeSink(Mutex::new(Some(to_server))));
        let r = rt.block_on(async {
            let (agent, _notes) = Peer::new(
                from_server,
                Arc::clone(&sink) as Arc<dyn linerpc::LineSink>,
                linerpc::Options::default(),
            );
            let cancel = CancellationToken::new();
            agent
                .call_value(
                    "initialize",
                    json!({"protocolVersion": "2025-06-18"}),
                    &cancel,
                )
                .await
                .unwrap();
            let call = agent.call_value(
                "tools/call",
                json!({"name": "ask_user", "arguments": {"question": "Which port?"}}),
                &cancel,
            );
            // Nobody answers: only the away answer can end the call in time.
            tokio::time::timeout(Duration::from_secs(10), call)
                .await
                .unwrap()
                .unwrap()
        });
        let text = r["content"][0]["text"].as_str().unwrap_or_default();
        assert!(text.starts_with("The user is away."), "tool result {r}");
        drop(sink.0.lock().unwrap().take()); // the agent exits: the server ends
        let (code, out, err) = served.join().unwrap();
        assert_eq!(code, exit::OK, "server: {err}\n{out}");
    });

    let paths = Paths::in_home(&e.dir.path().join("h")).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let recorded = rt.block_on(async {
        let store = Store::open(&paths.state).await.unwrap();
        let all = store
            .approvals(openchef_store::ApprovalFilter::default())
            .await
            .unwrap();
        store.close().await.unwrap();
        all
    });
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(
        (
            recorded[0].status,
            recorded[0].decided_by,
            recorded[0].summary.as_str()
        ),
        (
            ApprovalStatus::Answered,
            Some(openchef_core::DecidedBy::Unattended),
            "Which port?"
        )
    );
    let (code, out, err) = e.cli(&["cancel", &id]);
    assert_eq!(code, exit::OK, "cancel: {err}\n{out}");
}

#[test]
fn quota_command() {
    use openchef_quota::{Observation, Source, Window};

    let e = CliEnv::new();
    // `quota` does not start a daemon itself.
    let home = e.deps.home.clone().unwrap();
    (e.deps.start_daemon.as_ref().unwrap())(&Paths::in_home(&home).unwrap()).unwrap();
    let (code, out, err) = e.cli(&["quota"]);
    assert!(
        code == exit::OK && out.contains("no quota data yet"),
        "empty quota: {err}\n{out}"
    );
    let now = time::OffsetDateTime::now_utc();
    let quota = e.quota.lock().unwrap().clone().unwrap();
    quota.observe(Observation {
        pool: "claude-max".into(),
        source: Source::Stream,
        at: now,
        windows: vec![
            Window {
                name: "five_hour".into(),
                utilization: 0.72,
                resets_at: Some(now + Duration::from_hours(2)),
                duration: None,
            },
            Window {
                name: "weekly".into(),
                utilization: 0.1,
                resets_at: None,
                duration: None,
            },
        ],
        exhausted: false,
    });
    let (code, out, err) = e.cli(&["quota"]);
    assert_eq!(code, exit::OK, "{err}");
    for want in [
        "claude-max",
        "yellow",
        "five_hour",
        "72%",
        "in 2h00m",
        "weekly",
        "10%",
    ] {
        assert!(out.contains(want), "quota lacks {want:?}:\n{out}");
    }
    let (code, out, _) = e.cli(&["quota", "--json"]);
    let r: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(
        code == exit::OK && r["pools"][0]["health"] == "yellow",
        "quota --json:\n{out}"
    );
    let (code, out, err) = e.cli(&["quota", "probes", "off"]);
    assert!(
        code == exit::OK && out.contains("usage probes off"),
        "probes off: {err}\n{out}"
    );
    let (code, _, _) = e.cli(&["quota", "probes", "maybe"]);
    assert_eq!(code, exit::USAGE, "bad switch accepted");
}

/// `--sandbox` fails closed: a daemon that cannot sandbox refuses the task instead of
/// running it unconfined.
#[test]
fn sandbox_is_refused_without_a_sandbox() {
    let e = CliEnv::new();
    let (code, out, err) = e.start(&["run", "--sandbox", "anything"]);
    assert_ne!(code, exit::OK, "{out}");
    assert!(err.contains("cannot sandbox"), "{err}");
    assert_eq!(e.claude.remaining(), 0);
    let (_, list, _) = e.cli(&["status", "--all"]);
    assert!(!list.contains("anything"), "no task was created:\n{list}");
}

fn plan_json(titles: &[&str]) -> String {
    let steps: Vec<serde_json::Value> = titles
        .iter()
        .map(|t| {
            json!({"title": t, "prompt": format!("Do {t}"), "files": ["out.txt"], "verify": null,
                        "size": "small", "importance": "normal", "reason": "r"})
        })
        .collect();
    json!({"title": "Goal", "steps": steps}).to_string()
}

/// R5.1 acceptance: `pipeline` stops at the plan, `plan` shows it, `plan edit --file`
/// refuses an invalid plan and stores a valid one, `plan approve` runs it to done.
#[test]
fn pipeline_plan_edit_and_approve() {
    let e = CliEnv::new();
    e.claude.push([Turn::completed(plan_json(&["write out"]))]);
    let (code, out, err) = e.start(&["pipeline", "-q", "add", "out.txt"]);
    assert_eq!(code, exit::OK, "pipeline: {err}\n{out}");
    let id = task_id_from(&out);
    for want in [
        "plan for task",
        "(awaiting_approval): add out.txt",
        "⏸ plan ready: Goal (1 step)",
        "1. write out  [normal]",
        "verify: none",
        "approve: openchef plan approve",
    ] {
        assert!(out.contains(want), "pipeline output lacks {want:?}:\n{out}");
    }
    // A plan is no request, but it waits for the user as well.
    let (code, waiting, _) = e.cli(&["approvals"]);
    assert_eq!(code, exit::OK);
    assert!(
        waiting.contains(&format!("openchef plan {id}")),
        "{waiting}"
    );
    let (code, shown, _) = e.cli(&["plan", &id, "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&shown).unwrap();
    assert!(
        code == exit::OK && doc["steps"][0]["title"] == "write out",
        "{shown}"
    );

    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, plan_json(&[""])).unwrap();
    let (code, _, err) = e.cli(&["plan", "edit", &id, "--file", bad.to_str().unwrap()]);
    assert!(
        code != exit::OK && err.contains("not valid"),
        "invalid edit: {err}"
    );
    let good = dir.path().join("good.json");
    std::fs::write(&good, plan_json(&["first", "second"])).unwrap();
    let (code, out, err) = e.cli(&["plan", "edit", &id, "--file", good.to_str().unwrap()]);
    assert!(
        code == exit::OK && out.contains("2. second"),
        "edit: {err}\n{out}"
    );

    e.claude.push([
        Turn::editing("one", |d: &Path| {
            std::fs::write(d.join("out.txt"), "1").map_err(|e| e.to_string())
        }),
        Turn::editing("two", |d: &Path| {
            std::fs::write(d.join("out.txt"), "2").map_err(|e| e.to_string())
        }),
    ]);
    let (code, out, err) = e.cli(&["plan", "approve", &id]);
    assert!(
        code == exit::OK && out.contains("plan approved"),
        "approve: {err}\n{out}"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, detail, _) = e.cli(&["status", &id]);
        if detail.contains("done") && detail.contains("step 2  verified") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the plan did not finish:\n{detail}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let (code, _, err) = e.cli(&["plan", "approve", &id]);
    assert!(
        code != exit::OK && err.contains("only a plan awaiting approval"),
        "{err}"
    );
}

/// `pipeline --yes` runs a valid plan without stopping; `plan reject` cancels.
#[test]
fn pipeline_yes_and_reject() {
    let e = CliEnv::new();
    e.claude.push([
        Turn::completed(plan_json(&["auto"])),
        Turn::editing("done", |d: &Path| {
            std::fs::write(d.join("out.txt"), "x").map_err(|e| e.to_string())
        }),
    ]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "auto"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    assert!(
        out.contains("✔ done"),
        "--yes followed through the approval:\n{out}"
    );

    e.claude.push([Turn::completed(plan_json(&["never"]))]);
    let (_, out, _) = e.start(&["pipeline", "-q", "nope"]);
    let id = task_id_from(&out);
    let (code, out, err) = e.cli(&["plan", "reject", &id, "too", "risky"]);
    assert!(
        code == exit::OK && out.contains("cancelled"),
        "reject: {err}\n{out}"
    );
}

/// R5.2 acceptance: a reviewed pipeline step shows its findings in `status <task>`: the
/// reviewer's attempt by role, counts per status, and the finding still open.
#[test]
fn status_shows_review_findings() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    let findings = json!({"findings": [
        {"id": "F1", "severity": "blocker", "file": "out.txt", "line": 1,
         "claim": "out.txt is empty", "evidence": "the diff writes nothing", "fix": "write x"},
        {"id": "F2", "severity": "major", "file": "out.txt",
         "claim": "no trailing newline", "evidence": "POSIX text file", "fix": "add one"},
        {"id": "F3", "severity": "nit", "claim": "naming", "evidence": "style", "fix": "rename"}
    ]});
    codex.push([Turn::completed(findings.to_string())]);
    e.claude.push([
        Turn::completed(plan_json(&["write out"])),
        Turn::editing("done", |d: &Path| {
            std::fs::write(d.join("out.txt"), "x").map_err(|e| e.to_string())
        }),
        Turn::completed("FIXED F1"),
    ]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "-q", "write out.txt"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let id = task_id_from(&out);
    let (code, detail, err) = e.cli(&["status", &id]);
    assert_eq!(code, exit::OK, "{err}");
    for want in [
        "review codex on chatgpt-plus: succeeded",
        "findings 1 open, 1 fixed, 1 nit",
        "open     F2 major   out.txt  no trailing newline",
        "debate   2 of 6 turns",
    ] {
        assert!(detail.contains(want), "status lacks {want:?}:\n{detail}");
    }
    assert!(
        !detail.contains("F1 blocker"),
        "a fixed finding is only counted:\n{detail}"
    );
    let (_, json_out, _) = e.cli(&["status", &id, "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(
        doc["findings"].as_array().map(Vec::len),
        Some(3),
        "{json_out}"
    );
}

/// R5.3 acceptance: a planner proposing a `high` step gets a critic of another provider;
/// what the critic still reports after the last round is listed next to the plan and in
/// `status <task>`.
#[test]
fn plan_shows_open_council_findings() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    let high = || {
        json!({"title": "Goal", "steps": [{"title": "risky", "prompt": "Do it", "files": ["out.txt"],
            "verify": null, "size": "small", "importance": "high", "reason": "r"}]})
        .to_string()
    };
    e.claude
        .push([Turn::completed(high()), Turn::completed(high())]);
    let blocker = || {
        Turn::completed(
            json!({"findings": [{"id": "F1", "severity": "blocker", "contract": "step 1",
                "claim": "no rollback step", "evidence": "the plan", "fix": "add one"}]})
            .to_string(),
        )
    };
    codex.push([blocker(), blocker()]);
    let (code, out, err) = e.start(&["pipeline", "-q", "risky change"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let id = task_id_from(&out);
    let (code, shown, err) = e.cli(&["plan", &id]);
    assert_eq!(code, exit::OK, "{err}");
    for want in [
        "council findings still open (decide at approval):",
        "open     gpt/F1 blocker step 1  no rollback step",
    ] {
        assert!(shown.contains(want), "plan lacks {want:?}:\n{shown}");
    }
    let (_, detail, _) = e.cli(&["status", &id]);
    assert!(
        detail.contains("plan\n  attempt")
            && detail.contains("  findings 1 open")
            && detail.contains("council codex on chatgpt-plus: succeeded"),
        "status:\n{detail}"
    );
}

/// #52, R5.5: `pipeline --mode team --importance high` reaches the task, and `status`
/// shows both.
#[test]
fn pipeline_mode_and_importance_reach_the_task() {
    let e = CliEnv::new();
    e.claude.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let (code, out, err) = e.start(&[
        "pipeline",
        "--detach",
        "--mode",
        "team",
        "--importance",
        "high",
        "plan it",
    ]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let id = task_id_from(&out);
    let (_, json_out, _) = e.cli(&["status", &id, "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(doc["task"]["mode"], "team", "{json_out}");
    assert_eq!(doc["task"]["importance"], "high", "{json_out}");
    let (_, detail, _) = e.cli(&["status", &id]);
    assert!(
        detail.contains("(pipeline, team, high importance)"),
        "{detail}"
    );
    let (code, _, err) = e.cli(&["cancel", &id]);
    assert_eq!(code, exit::OK, "{err}");
}

/// Runs a task that writes `file` and returns its id once it is done.
fn done_task(e: &CliEnv, file: &'static str, text: &'static str) -> String {
    e.claude.push([Turn::editing("done", move |d: &Path| {
        std::fs::write(d.join(file), text).map_err(|e| e.to_string())
    })]);
    let (code, out, err) = e.start(&["run", "-q", "write it"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    task_id_from(&out)
}

/// R5.5: `openchef merge` fast-forwards a clean branch, makes a merge commit when the
/// user's branch moved, refuses uncommitted changes and reports a conflict unchanged.
#[test]
fn merge_brings_a_task_into_the_users_branch() {
    let e = CliEnv::new();
    let first = done_task(&e, "a.txt", "a\n");
    let (code, out, err) = e.cli(&["merge", &first]);
    assert_eq!(code, exit::OK, "{err}");
    assert!(out.starts_with("fast-forwarded main to openchef/"), "{out}");
    assert!(e.repo.join("a.txt").exists());

    let second = done_task(&e, "b.txt", "b\n");
    std::fs::write(e.repo.join("mine.txt"), "m\n").unwrap();
    git(&e.repo, &["add", "mine.txt"]);
    let (code, _, err) = e.cli(&["merge", &second]);
    assert_eq!(code, exit::FAILURE, "a staged change is refused");
    assert!(err.contains("uncommitted changes"), "{err}");
    git(&e.repo, &["commit", "--quiet", "-m", "mine"]);
    let (code, out, err) = e.cli(&["merge", &second]);
    assert_eq!(code, exit::OK, "{err}");
    assert!(
        out.starts_with("merged openchef/") && out.contains(" into main ("),
        "{out}"
    );
    assert!(e.repo.join("b.txt").exists());

    let third = done_task(&e, "mine.txt", "theirs\n");
    std::fs::write(e.repo.join("mine.txt"), "ours\n").unwrap();
    git(&e.repo, &["commit", "--quiet", "-am", "ours"]);
    let (code, out, err) = e.cli(&["merge", &third]);
    assert_eq!(code, exit::FAILURE, "{err}\n{out}");
    assert!(out.contains("conflicts in mine.txt"), "{out}");
    assert_eq!(
        std::fs::read_to_string(e.repo.join("mine.txt")).unwrap(),
        "ours\n",
        "the conflict was aborted"
    );
    let (code, _, err) = e.cli(&["merge", "zzzzzzzzzz"]);
    assert_eq!(code, exit::FAILURE, "{err}");
}

/// R5 exit criterion (§19): a plan of `steps` `(title, files)` at `importance`, with no
/// verification but `verify` on every step.
fn plan_of(steps: &[(&str, &str)], importance: &str, verify: Option<&str>) -> String {
    let steps: Vec<serde_json::Value> = steps
        .iter()
        .map(|(title, file)| {
            json!({"title": title, "prompt": format!("write {file}"), "files": [file],
                "verify": verify, "size": "small", "importance": importance, "reason": "r"})
        })
        .collect();
    json!({"title": "Goal", "steps": steps}).to_string()
}

fn findings(list: &[(&str, &str, Option<&str>)]) -> String {
    let f: Vec<serde_json::Value> = list
        .iter()
        .map(|(id, severity, file)| {
            json!({"id": id, "severity": severity, "file": file, "claim": format!("{id} is wrong"),
                "evidence": "see the diff", "fix": "change it"})
        })
        .collect();
    json!({ "findings": f }).to_string()
}

/// Writes `file` in the agent's worktree.
fn writes(file: &'static str) -> Turn {
    Turn::editing("done", move |d: &Path| {
        std::fs::write(d.join(file), format!("{file}\n")).map_err(|e| e.to_string())
    })
}

/// Writes `s<N>.txt` for the team worker of step N (`<task>.step-N`).
fn writes_own_step() -> Turn {
    Turn::editing("done", |d: &Path| {
        let name = d.file_name().unwrap().to_string_lossy().into_owned();
        let n = name
            .rsplit_once(".step-")
            .map_or("0", |(_, n)| n)
            .to_owned();
        std::fs::write(d.join(format!("s{n}.txt")), "x\n").map_err(|e| e.to_string())
    })
}

/// The files on the task's branch.
fn task_files(e: &CliEnv, id: &str) -> Vec<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&e.repo)
        .args(["ls-tree", "-r", "--name-only", &format!("openchef/{id}")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// R5 exit: a `high` multi-step pipeline across two providers, isolated: council,
/// a review per step and the integration audit by the provider that implemented no
/// step; then `merge` brings it into the user's branch.
#[test]
fn e2e_high_pipeline_isolated_across_providers() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    e.claude.push([
        Turn::completed(plan_of(
            &[("a", "a.txt"), ("b", "b.txt")],
            "high",
            Some("git --version"),
        )),
        writes("a.txt"),
        writes("b.txt"),
    ]);
    codex.push([
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[("F1", "nit", Some("b.txt"))])),
    ]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "--importance", "high", "build it"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    for want in [
        "plan critique by gpt",
        "review by gpt",
        "integration audit by gpt",
        "integration audit: no blockers or majors",
    ] {
        assert!(out.contains(want), "output lacks {want:?}:\n{out}");
    }
    let id = task_id_from(&out);
    assert_eq!(task_files(&e, &id), ["a.txt", "b.txt"]);
    let (_, detail, _) = e.cli(&["status", &id]);
    for want in [
        "(pipeline, high importance)",
        "status   done",
        "audit\n",
        "audit codex on chatgpt-plus: succeeded",
        "findings 1 nit",
    ] {
        assert!(detail.contains(want), "status lacks {want:?}:\n{detail}");
    }
    let (_, plan, _) = e.cli(&["plan", &id]);
    assert!(
        !plan.contains("F1"),
        "the audit's findings are not the plan's:\n{plan}"
    );
    let (_, json_out, _) = e.cli(&["status", &id, "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    let audit = doc["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["phase"] == "audit")
        .unwrap();
    assert!(
        audit["attempt"].as_i64().is_some(),
        "who raised it: {audit}"
    );
    let (code, merged, err) = e.cli(&["merge", &id]);
    assert_eq!(code, exit::OK, "{err}");
    assert!(merged.starts_with("fast-forwarded"), "{merged}");
    assert_eq!(codex.turns().len(), 4, "critic, two reviews, auditor");
}

/// R5 exit: the same in `team` mode: disjoint steps side by side, the queue integrates
/// them, an audit blocker comes back as one fix step.
#[test]
fn e2e_high_pipeline_team_with_an_audit_fix() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    e.claude.push([
        Turn::completed(plan_of(
            &[("one", "s1.txt"), ("two", "s2.txt")],
            "high",
            None,
        )),
        writes_own_step(),
        writes_own_step(),
        writes("s1.txt"),
    ]);
    codex.push([
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[("F1", "blocker", Some("s1.txt"))])),
    ]);
    let (code, out, err) = e.start(&[
        "pipeline",
        "--yes",
        "--mode",
        "team",
        "--importance",
        "high",
        "-q",
        "build it",
    ]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    assert!(
        out.contains("integration audit: 1 finding(s) (F1) go to step 3"),
        "{out}"
    );
    let id = task_id_from(&out);
    assert_eq!(task_files(&e, &id), ["s1.txt", "s2.txt"]);
    let (_, detail, _) = e.cli(&["status", &id]);
    for want in [
        "(pipeline, team, high importance)",
        "step 3  verified Fix the integration audit's findings",
        "findings 1 fixed",
    ] {
        assert!(detail.contains(want), "status lacks {want:?}:\n{detail}");
    }
    assert_eq!(
        codex.turns().len(),
        4,
        "no review of the fix step, no second audit"
    );
}

/// R5 exit: debate depth follows importance: `low` gets no other provider at all,
/// `normal` one review per step and no council or audit.
#[test]
fn e2e_debate_depth_follows_importance() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    e.claude.push([
        Turn::completed(plan_of(&[("a", "a.txt")], "low", None)),
        writes("a.txt"),
    ]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "-q", "--importance", "low", "cheap"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    assert!(codex.turns().is_empty(), "low: no debate");

    e.claude.push([
        Turn::completed(plan_of(&[("a", "a.txt"), ("b", "b.txt")], "normal", None)),
        writes("a.txt"),
        writes("b.txt"),
    ]);
    codex.push([
        Turn::completed(findings(&[])),
        Turn::completed(findings(&[])),
    ]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "-q", "usual"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let turns = codex.turns();
    assert!(
        turns.len() == 2
            && turns
                .iter()
                .all(|t| t.starts_with("You are the reviewer (round 1)")),
        "normal: one review per step, no council or audit: {turns:?}"
    );
}

/// R5 exit: the quota breaker: an implementer out of quota fails over to the other
/// provider, whose work is reviewed by the first; the task is done.
#[test]
fn e2e_quota_failover_mid_pipeline() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    e.claude.push([
        Turn::completed(plan_of(&[("a", "a.txt")], "normal", Some("git --version"))),
        Turn::failing(FailureKind::QuotaExhausted, "out of quota"),
        Turn::completed(findings(&[])),
    ]);
    codex.push([writes("a.txt")]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "-q", "failover"]);
    assert_eq!(code, exit::OK, "{err}\n{out}");
    let id = task_id_from(&out);
    let (_, detail, _) = e.cli(&["status", &id]);
    for want in [
        "claude on claude-max: failed_over",
        "codex on chatgpt-plus: succeeded",
        "review claude on claude-max: succeeded",
    ] {
        assert!(detail.contains(want), "status lacks {want:?}:\n{detail}");
    }
}

/// R5 exit: the stagnation breaker: the same verification failure twice escalates once
/// to the other provider, then the task needs attention.
#[test]
fn e2e_stagnation_escalates_then_needs_attention() {
    let e = CliEnv::with_reviewer();
    let codex = e.codex.clone().unwrap();
    e.claude.push([
        Turn::completed(plan_of(
            &[("a", "a.txt")],
            "normal",
            Some("git cat-file -e HEAD:never.txt"),
        )),
        writes("a.txt"),
        Turn::completed("tried again"),
    ]);
    codex.push([Turn::completed("tried something else")]);
    let (code, out, err) = e.start(&["pipeline", "--yes", "-q", "stuck"]);
    assert_eq!(code, exit::FAILURE, "{err}\n{out}");
    assert!(out.contains("stagnated"), "{out}");
    let id = task_id_from(&out);
    let (_, detail, _) = e.cli(&["status", &id]);
    assert!(detail.contains("status   needs_attention"), "{detail}");
    assert_eq!(codex.turns().len(), 1, "one escalation turn");
}

/// R6.1: the TUI over the in-process daemon: it lists a task started from the CLI,
/// opens it like a user (Enter) and shows its events live until it is done; quitting
/// leaves the daemon running.
#[test]
fn tui_lists_and_follows_a_task() {
    use openchef_tui::{App, Control, Msg};
    let e = CliEnv::new();
    let paths = Paths::in_home(&e.dir.path().join("h")).unwrap();
    // The TUI dials a running daemon; start it as the CLI would.
    (e.deps.start_daemon.clone().unwrap())(&paths).unwrap();
    e.claude.push([Turn::editing("all done", |d: &Path| {
        std::fs::write(d.join("tui.txt"), "x").map_err(|e| e.to_string())
    })]);
    let socket = paths.socket.clone();
    let connect: openchef_tui::Connect = Arc::new(move |_: openchef_tui::Dial| {
        let socket = socket.clone();
        Box::pin(async move {
            openchef_api::Client::dial(&socket, "tui-test")
                .await
                .map_err(|e| e.to_string())
        })
    });
    let started = std::sync::Mutex::new(false);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = rt.block_on(async {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let (sender, messages) = tokio::sync::mpsc::channel(64);
        let deadline = Instant::now() + Duration::from_secs(20);
        let observe = |app: &App| {
            assert!(
                Instant::now() < deadline,
                "the TUI never showed the task done: {app:?}"
            );
            let mut started = started.lock().unwrap();
            if app.link == openchef_tui::Link::Up && !*started {
                *started = true;
                // The CLI runs its own runtime: off this one's thread.
                let (code, out, err) = std::thread::scope(|s| {
                    s.spawn(|| e.start(&["run", "--detach", "write tui.txt"]))
                        .join()
                        .unwrap()
                });
                assert_eq!(code, exit::OK, "{err}{out}");
            }
            match &app.opened {
                None if !app.tasks.is_empty() => {
                    // The input has the keys at start (D-047): tab to the task list.
                    let k = if app.focus == openchef_tui::Focus::List {
                        crossterm::event::KeyCode::Enter
                    } else {
                        crossterm::event::KeyCode::Tab
                    };
                    Control::Inject(Msg::Key(crossterm::event::KeyEvent::new(
                        k,
                        crossterm::event::KeyModifiers::NONE,
                    )))
                }
                Some(o)
                    if o.transcript
                        .lines()
                        .iter()
                        .any(|l| l.to_string().contains("✔ done"))
                        // The list refresh that the status change triggers, too.
                        && app.tasks.first().is_some_and(|t| t.status == "done") =>
                {
                    Control::Stop
                }
                _ => Control::Continue,
            }
        };
        openchef_tui::session(
            &mut terminal,
            App::default(),
            sender,
            messages,
            connect,
            no_editor(),
            observe,
        )
        .await
        .unwrap()
    });
    let o = app.opened.unwrap();
    let text: Vec<String> = o
        .transcript
        .lines()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        text.iter().any(|l| l.starts_with("▸ Step 1"))
            && text.iter().any(|l| l.contains("✓ step 1 done")),
        "{text:#?}"
    );
    assert_eq!(app.tasks[0].status, "done");
    let (code, _, err) = e.cli(&["status"]);
    assert_eq!(code, exit::OK, "the daemon outlives the TUI: {err}");
}

/// An editor for TUI tests that never runs.
fn no_editor() -> openchef_tui::Editor {
    Arc::new(|_: &str| Err("no editor in tests".to_owned()))
}

/// R6.3: a pipeline's plan is reviewed and approved in the TUI's plan box, and the TUI
/// follows the task to done.
#[test]
fn tui_approves_a_plan() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use openchef_tui::{App, Control, Modal, Msg};
    let e = CliEnv::new();
    let paths = Paths::in_home(&e.dir.path().join("h")).unwrap();
    e.claude.push([
        Turn::completed(plan_json(&["write it"])),
        Turn::editing("done", |d: &Path| {
            std::fs::write(d.join("out.txt"), "x").map_err(|e| e.to_string())
        }),
    ]);
    let (code, out, err) = e.start(&["pipeline", "--detach", "plan then write"]);
    assert_eq!(code, exit::OK, "{err}{out}");
    let id = task_id_from(&out);
    let socket = paths.socket.clone();
    let connect: openchef_tui::Connect = Arc::new(move |_: openchef_tui::Dial| {
        let socket = socket.clone();
        Box::pin(async move {
            openchef_api::Client::dial(&socket, "tui-test")
                .await
                .map_err(|e| e.to_string())
        })
    });
    let press = |c: char| {
        Control::Inject(Msg::Key(KeyEvent::new(
            KeyCode::Char(c),
            KeyModifiers::NONE,
        )))
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = rt.block_on(async {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        let (sender, messages) = tokio::sync::mpsc::channel(64);
        let deadline = Instant::now() + Duration::from_secs(20);
        let observe = |app: &App| {
            assert!(
                Instant::now() < deadline,
                "the plan was never approved: {app:?}"
            );
            let Some(o) = &app.opened else {
                return if app.tasks.iter().any(|t| t.id == id) {
                    // The input has the keys at start (D-047): tab to the task list.
                    let k = if app.focus == openchef_tui::Focus::List {
                        KeyCode::Enter
                    } else {
                        KeyCode::Tab
                    };
                    Control::Inject(Msg::Key(KeyEvent::new(k, KeyModifiers::NONE)))
                } else {
                    Control::Continue
                };
            };
            let status = o.detail.as_ref().map(|d| d.task.status.as_str());
            match (&app.modal, status) {
                // The box opens by itself (D-047); keys in its first moments are
                // dropped, so `1` is pressed again on the next round until it lands.
                (Some(Modal::Plan { plan: Some(_), .. }), _) => press('1'),
                // The detail can report done before the event reaches the transcript.
                (None, Some("done"))
                    if o.transcript
                        .lines()
                        .iter()
                        .any(|l| l.to_string().contains("✔ done")) =>
                {
                    Control::Stop
                }
                _ => Control::Continue,
            }
        };
        openchef_tui::session(
            &mut terminal,
            App::default(),
            sender,
            messages,
            connect,
            no_editor(),
            observe,
        )
        .await
        .unwrap()
    });
    assert!(
        app.opened
            .unwrap()
            .transcript
            .lines()
            .iter()
            .any(|l| l.to_string().contains("✔ done"))
    );
}

/// R7.O6: `openchef chat` says one thing in the folder's latest conversation and
/// prints Chef's answer; the next message continues the same conversation.
#[test]
fn chat_prints_chefs_answer() {
    let e = CliEnv::new();
    let (code, out, err) = e.cli(&["chat", "add", "a", "dark", "mode"]);
    assert_eq!(
        (code, out.as_str()),
        (exit::OK, "chef heard: add a dark mode\n"),
        "{err}"
    );
    let (code, out, err) = e.cli(&["chat", "--json", "dark by default"]);
    assert_eq!(code, exit::OK, "{err}");
    let m: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(m["role"], "chef");
    assert_eq!(m["text"], "chef heard: dark by default");
    let first = m["conversation"].clone();
    let (_, out, _) = e.cli(&["chat", "--json", "and a toggle"]);
    let m: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        m["conversation"], first,
        "the latest conversation continues"
    );
    // Found on a machine where nobody was signed in: the line about another agent taking
    // over was printed as the answer, and the real one was never seen.
    let (code, out, _) = e.cli(&["chat", "take over"]);
    assert_eq!((code, out.as_str()), (exit::OK, "chef heard: take over\n"));
    // Chef says something and works on (seen live: "now I look at the page"): what it
    // says at the end of the same turn is part of the answer, and `--json` prints that.
    let (code, out, _) = e.cli(&["chat", "look closely"]);
    assert_eq!(
        (code, out.as_str()),
        (exit::OK, "chef heard: look closely\n\nit holds\n")
    );
    let (_, out, _) = e.cli(&["chat", "--json", "look closely"]);
    let m: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(m["text"], "it holds");
    // Seen live: Chef waited for the user's yes and the command said nothing, as if it
    // hung. It says once what waits and how to answer, beside the answer, not in it.
    let (code, out, err) = e.cli(&["chat", "may I run it"]);
    assert_eq!(
        (code, out.as_str()),
        (exit::OK, "chef heard: may I run it\n")
    );
    assert!(
        err.matches("Bash: make demo").count() == 1 && err.contains("allow: openchef approve "),
        "{err}"
    );
    // #704: Chef moves the work to another project: the answer comes from there.
    let other = e.dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let said = format!("move to {}", other.display());
    let (code, out, err) = e.cli(&["chat", &said]);
    assert_eq!(
        (code, out.as_str()),
        (exit::OK, format!("chef heard: {said}\n").as_str()),
        "{err}"
    );
}

/// D-156: the hook after Chef's last words needs neither a daemon nor a token.
#[test]
fn turn_ends_answers_the_hook() {
    let home = tempfile::tempdir().unwrap();
    let (from_cli, to_test) = std::io::pipe().unwrap();
    let writer = Mutex::new(Some(to_test));
    let mut deps = deps_for(home.path());
    deps.mcp_stdio = Some(Arc::new(move || {
        let call =
            r#"{"tool_response":[{"type":"text","text":"said (message 4); your turn ends here"}]}"#;
        (
            Box::new(call.as_bytes()) as Box<dyn std::io::Read + Send>,
            Box::new(writer.lock().unwrap().take().unwrap()) as Box<dyn std::io::Write + Send>,
        )
    }));
    let (code, _, err) = cli_with(&deps, &["mcp", "turn-ends"]);
    assert_eq!(code, exit::OK, "{err}");
    let answer: serde_json::Value = serde_json::from_reader(from_cli).unwrap();
    assert_eq!(answer["continue"], false);
}
