//! Ported from `internal/daemon/daemon_test.go`, on Unix and Windows (R3.3); the lock
//! test runs everywhere.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use openchef_daemon::{Error, Lock};

#[test]
fn lock_is_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon.lock");
    let mut l = Lock::acquire(&path).unwrap();
    assert!(
        matches!(Lock::acquire(&path), Err(Error::Running)),
        "second acquire"
    );
    l.release().unwrap();
    l.release().unwrap(); // idempotent
    let mut again = Lock::acquire(&path).unwrap();
    again.release().unwrap();
}

#[cfg(any(unix, windows))]
mod socket {
    use openchef_api::{
        CODE_NOT_INITIALIZED, CODE_VERSION_MISMATCH, Client, InitializeParams, METHOD_INITIALIZE,
        METHOD_STATUS,
    };
    use openchef_runtime::linerpc;
    use serde_json::{Value, json};

    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use openchef_config::Paths;
    use openchef_daemon::{Method, Options, run};
    use tokio_util::sync::CancellationToken;

    use super::{Error, Lock};

    /// A home whose socket path stays under the socket path limit (temp dirs on macOS
    /// are long).
    fn short_home() -> (Paths, tempfile::TempDir) {
        #[cfg(unix)]
        let dir = tempfile::Builder::new()
            .prefix("oc")
            .tempdir_in("/tmp")
            .unwrap();
        #[cfg(windows)]
        let dir = tempfile::Builder::new().prefix("oc").tempdir().unwrap();
        (Paths::in_home(&dir.path().join("h")).unwrap(), dir)
    }

    /// Only the owner may use the socket: mode 0600.
    #[cfg(unix)]
    fn assert_owner_only(socket: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(socket).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "socket must be owner-only: {mode:o}");
    }

    /// Only the owner may use the socket: a protected DACL with one full-control ACE
    /// for the current user, nothing inherited (the counterpart of 0600).
    #[cfg(windows)]
    fn assert_owner_only(socket: &std::path::Path) {
        let out = std::process::Command::new("icacls")
            .arg(socket)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let aces: Vec<&str> = text.lines().take_while(|l| !l.trim().is_empty()).collect();
        let user = std::env::var("USERNAME").unwrap().to_lowercase();
        assert!(
            aces.len() == 1
                && aces[0].ends_with(":(F)")
                && aces[0].to_lowercase().contains(&format!("\\{user}:")),
            "socket must be owner-only: {text}"
        );
    }

    struct Running {
        paths: Paths,
        shutdown: CancellationToken,
        done: tokio::task::JoinHandle<Result<(), Error>>,
        _dir: Option<tempfile::TempDir>,
    }

    async fn start(
        methods: HashMap<String, Method>,
        on_stop: Option<openchef_daemon::OnStop>,
        home: Option<Paths>,
    ) -> Running {
        let (paths, dir) = if let Some(p) = home {
            (p, None)
        } else {
            let (p, d) = short_home();
            (p, Some(d))
        };
        let shutdown = CancellationToken::new();
        let options = Options {
            paths: paths.clone(),
            version: "test".into(),
            methods,
            on_stop,
            init: None,
            shutdown: shutdown.clone(),
        };
        let done = tokio::spawn(run(options));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match Client::dial(&paths.socket, "test").await {
                Ok(c) => {
                    c.close();
                    break;
                }
                Err(e) => {
                    assert!(!done.is_finished(), "daemon exited");
                    assert!(Instant::now() < deadline, "daemon not up: {e}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
        Running {
            paths,
            shutdown,
            done,
            _dir: dir,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn status_and_single_instance() {
        let r = start(HashMap::new(), None, None).await;
        let c = Client::dial(&r.paths.socket, "test").await.unwrap();
        assert_eq!(
            (
                c.daemon.version.as_str(),
                c.daemon.daemon_version.as_str(),
                c.daemon.pid
            ),
            ("openchef.v1", "test", std::process::id())
        );
        // `start` proves readiness with a probe connection that it closes at once; the
        // server deregisters it asynchronously, so wait until only `c` is counted.
        let deadline = Instant::now() + Duration::from_secs(5);
        let st = loop {
            let st = c.status().await.unwrap();
            if st.connections == 1 || Instant::now() >= deadline {
                break st;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(
            (st.socket.clone(), st.connections),
            (r.paths.socket.clone(), 1)
        );
        let second = Options {
            paths: r.paths.clone(),
            version: "x".into(),
            methods: HashMap::new(),
            on_stop: None,
            init: None,
            shutdown: CancellationToken::new(),
        };
        assert!(
            matches!(run(second).await, Err(Error::Running)),
            "second daemon"
        );
        // The refused second daemon must not have removed the first one's socket.
        c.status().await.unwrap();
        assert_owner_only(&r.paths.socket);
        c.close();
        r.shutdown.cancel();
        r.done.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stop_removes_socket_and_lock() {
        let stopped = Arc::new(AtomicBool::new(false));
        let on_stop: openchef_daemon::OnStop = {
            let stopped = Arc::clone(&stopped);
            Box::new(move || {
                Box::pin(async move {
                    stopped.store(true, Ordering::SeqCst);
                    Ok(())
                })
            })
        };
        let r = start(HashMap::new(), Some(on_stop), None).await;
        let c = Client::dial(&r.paths.socket, "test").await.unwrap();
        c.stop().await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), r.done)
            .await
            .expect("daemon did not stop")
            .unwrap()
            .unwrap();
        assert!(stopped.load(Ordering::SeqCst), "on_stop did not run");
        assert!(!r.paths.socket.exists(), "socket left behind");
        let mut l = Lock::acquire(&r.paths.lock).expect("lock still held");
        l.release().unwrap();
        assert!(matches!(
            Client::dial(&r.paths.socket, "test").await,
            Err(openchef_api::Error::NotRunning)
        ));
    }

    /// Tasks go on as soon as the daemon has its services: when the socket cannot be
    /// opened after that, they are stopped, not left running.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_socket_that_cannot_be_opened_stops_what_started() {
        let (paths, _dir) = short_home();
        // A folder where the socket goes cannot be removed as a stale file.
        std::fs::create_dir_all(paths.socket.join("in-the-way")).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let on_stop: openchef_daemon::OnStop = {
            let stopped = Arc::clone(&stopped);
            Box::new(move || {
                Box::pin(async move {
                    stopped.store(true, Ordering::SeqCst);
                    Ok(())
                })
            })
        };
        let failed = run(Options {
            paths,
            version: "test".into(),
            methods: HashMap::new(),
            on_stop: Some(on_stop),
            init: None,
            shutdown: CancellationToken::new(),
        })
        .await;
        assert!(failed.is_err());
        assert!(stopped.load(Ordering::SeqCst), "on_stop did not run");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stale_socket_is_replaced() {
        let (paths, _dir) = short_home();
        std::fs::create_dir_all(&paths.home).unwrap();
        std::fs::write(&paths.socket, "left by a crashed daemon").unwrap();
        let r = start(HashMap::new(), None, Some(paths)).await;
        let c = Client::dial(&r.paths.socket, "test").await.unwrap();
        c.status().await.unwrap();
        c.close();
        r.shutdown.cancel();
        r.done.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn protocol_guards() {
        let echo: Method = Arc::new(|conn, params, _cancel| {
            Box::pin(async move {
                conn.notify("test/notified", params.clone())
                    .await
                    .map_err(|e| linerpc::RpcError::server(e.to_string()))?;
                Ok(params)
            })
        });
        let r = start(HashMap::from([("test/echo".to_owned(), echo)]), None, None).await;
        let mut c = Client::dial(&r.paths.socket, "test").await.unwrap();
        let out: Value = c.call("test/echo", json!({"n": 7})).await.unwrap();
        assert_eq!(out["n"], 7);
        let n = tokio::time::timeout(Duration::from_secs(5), c.notification())
            .await
            .expect("no notification")
            .unwrap();
        assert_eq!(n.method, "test/notified");
        match c.call::<Value>("nope", Value::Null).await {
            // After an update an old daemon may still run: the user learns what to do.
            Err(e @ openchef_api::Error::UnknownMethod(_)) => {
                let said = e.to_string();
                assert!(
                    said.contains("\"nope\"") && said.contains("openchef daemon stop"),
                    "{said}"
                );
            }
            other => panic!("unknown method = {other:?}"),
        }
        // A raw peer that skips initialize, and one with the wrong version.
        let raw = openchef_api::transport::dial(&r.paths.socket, linerpc::Options::default())
            .await
            .unwrap();
        let none = CancellationToken::new();
        match raw.peer.call_value(METHOD_STATUS, Value::Null, &none).await {
            Err(linerpc::Error::Rpc { error, .. }) => assert_eq!(error.code, CODE_NOT_INITIALIZED),
            other => panic!("status before initialize = {other:?}"),
        }
        let old = InitializeParams {
            version: "openchef.v0".into(),
            client: "old".into(),
            token: None,
        };
        match raw.peer.call_value(METHOD_INITIALIZE, old, &none).await {
            Err(linerpc::Error::Rpc { error, .. }) => assert_eq!(error.code, CODE_VERSION_MISMATCH),
            other => panic!("old version = {other:?}"),
        }
        raw.shutdown();
        c.close();
        r.shutdown.cancel();
        r.done.await.unwrap().unwrap();
    }

    /// A connection with `token` is refused before any call.
    async fn refused_at_initialize(socket: &std::path::Path, token: Option<String>) {
        let raw = openchef_api::transport::dial(socket, linerpc::Options::default())
            .await
            .unwrap();
        let p = InitializeParams {
            version: openchef_api::VERSION.into(),
            client: "agent".into(),
            token: token.clone(),
        };
        match raw
            .peer
            .call_value(METHOD_INITIALIZE, p, &CancellationToken::new())
            .await
        {
            Err(linerpc::Error::Rpc { error, .. }) => {
                assert_eq!(error.code, openchef_api::CODE_UNAUTHORIZED, "{token:?}");
            }
            other => panic!("{token:?} = {other:?}"),
        }
        raw.shutdown();
    }

    /// `method` is refused as unauthorized on this connection.
    async fn refused(c: &Client, method: &str, params: Value) {
        match c.call::<Value>(method, params).await {
            Err(openchef_api::Error::Rpc(linerpc::Error::Rpc { error, .. })) => {
                assert_eq!(error.code, openchef_api::CODE_UNAUTHORIZED, "{method}");
            }
            other => panic!("{method} = {other:?}"),
        }
    }

    /// D-048 (#45): every connection shows a token; a task's ask-only token may ask
    /// questions for that task and do nothing else, so an agent cannot settle its own
    /// requests.
    #[tokio::test(flavor = "multi_thread")]
    async fn tokens_limit_what_a_connection_may_do() {
        let echo: Method = Arc::new(|_conn, params, _cancel| Box::pin(async move { Ok(params) }));
        let (tx, rx) = std::sync::mpsc::channel();
        let init: openchef_daemon::Init = Box::new(move |tokens| {
            Box::pin(async move {
                tx.send((tokens.ask("abc123"), tokens.chef()))
                    .map_err(|e| e.to_string())?;
                let methods = [
                    openchef_api::METHOD_APPROVAL_ASK,
                    openchef_api::METHOD_APPROVAL_DECIDE,
                    openchef_api::METHOD_CHEF_ACT,
                    "task/list",
                ]
                .into_iter()
                .map(|m| (m.to_owned(), Arc::clone(&echo)))
                .collect();
                Ok(openchef_daemon::Services {
                    methods,
                    on_stop: None,
                })
            })
        });
        let (paths, _dir) = short_home();
        let shutdown = CancellationToken::new();
        let done = tokio::spawn(run(Options {
            paths: paths.clone(),
            version: "test".into(),
            methods: HashMap::new(),
            on_stop: None,
            init: Some(init),
            shutdown: shutdown.clone(),
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        let user = loop {
            if let Ok(c) = Client::dial(&paths.socket, "user").await {
                break c;
            }
            assert!(Instant::now() < deadline, "daemon never came up");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let (ask, chef) = rx.recv().unwrap();
        #[cfg(unix)]
        assert_owner_only(&paths.token);

        // No token, or a token of no daemon of ours: refused at initialize.
        for token in [
            None,
            Some("user:0000".to_owned()),
            Some(ask.replace("abc123", "zzz999")),
            Some("chef:forged".to_owned()),
        ] {
            refused_at_initialize(&paths.socket, token).await;
        }

        // The ask-only token: its own task's questions, nothing else.
        let agent = Client::dial_with_token(&paths.socket, "agent", ask)
            .await
            .unwrap();
        let mine: Value = agent
            .call(openchef_api::METHOD_APPROVAL_ASK, json!({"task": "abc123"}))
            .await
            .unwrap();
        assert_eq!(mine["task"], "abc123");
        for (method, params) in [
            (openchef_api::METHOD_APPROVAL_ASK, json!({"task": "other1"})),
            (
                openchef_api::METHOD_APPROVAL_DECIDE,
                json!({"id": 1, "verdict": "allow"}),
            ),
            ("task/list", json!({})),
            (METHOD_STATUS, Value::Null),
        ] {
            refused(&agent, method, params).await;
        }
        // Chef's token: its tools, nothing else — not even deciding requests directly.
        let chef = Client::dial_with_token(&paths.socket, "chef", chef)
            .await
            .unwrap();
        let acted: Value = chef
            .call(openchef_api::METHOD_CHEF_ACT, json!({"tool": "cancel"}))
            .await
            .unwrap();
        assert_eq!(acted["tool"], "cancel");
        for method in [
            openchef_api::METHOD_APPROVAL_DECIDE,
            openchef_api::METHOD_APPROVAL_ASK,
            "task/list",
        ] {
            refused(&chef, method, json!({"task": "abc123"})).await;
        }
        // The user may do anything.
        let decided: Value = user
            .call(openchef_api::METHOD_APPROVAL_DECIDE, json!({"id": 1}))
            .await
            .unwrap();
        assert_eq!(decided["id"], 1);
        agent.close();
        user.close();
        shutdown.cancel();
        done.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dial_without_daemon() {
        let (paths, _dir) = short_home();
        assert!(matches!(
            Client::dial(&paths.socket, "test").await,
            Err(openchef_api::Error::NotRunning)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn socket_path_too_long() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(
            "a-directory-name-long-enough-to-push-the-socket-path-past-the-unix-limit-for-sure",
        );
        let options = Options {
            paths: Paths::in_home(&home).unwrap(),
            version: "x".into(),
            methods: HashMap::new(),
            on_stop: None,
            init: None,
            shutdown: CancellationToken::new(),
        };
        assert!(matches!(
            run(options).await,
            Err(Error::SocketPathTooLong { .. })
        ));
    }

    /// A detached daemon outlives its starter and stops on request.
    #[tokio::test(flavor = "multi_thread")]
    async fn start_detached() {
        let (paths, _dir) = short_home();
        let d = openchef_daemon::Detached {
            exe: env!("CARGO_BIN_EXE_daemon-test-helper").into(),
            args: vec![paths.home.clone().into_os_string()],
            env: None,
            log_path: paths.logs.join("daemon.log"),
            socket: paths.socket.clone(),
            timeout: Duration::from_secs(10),
        };
        let info = openchef_daemon::start_detached(&d).await.unwrap();
        assert!(
            info.pid != std::process::id() && info.pid > 0,
            "pid {}",
            info.pid
        );
        let c = Client::dial(&paths.socket, "test").await.unwrap();
        c.stop().await.unwrap();
        let closed = c.closed();
        tokio::time::timeout(Duration::from_secs(15), closed.cancelled())
            .await
            .expect("detached daemon did not stop");
        c.close();
    }

    /// The daemon has a console for the CLIs it runs to share; without one, Windows opens
    /// a window for each of them.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_detached_daemon_has_a_console() {
        let (paths, _dir) = short_home();
        let d = openchef_daemon::Detached {
            exe: env!("CARGO_BIN_EXE_daemon-test-helper").into(),
            args: vec!["--console".into()],
            env: None,
            log_path: paths.logs.join("daemon.log"),
            socket: paths.socket.clone(),
            timeout: Duration::from_secs(10),
        };
        let err = openchef_daemon::start_detached(&d)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("console true"), "{err}");
    }

    /// #483: a daemon that exits during start says why in the error, not only where its
    /// log is: the TUI and `openchef daemon start` show that line.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_start_says_what_the_daemon_said() {
        let (paths, _dir) = short_home();
        let log_path = paths.logs.join("daemon.log");
        std::fs::create_dir_all(&paths.logs).unwrap();
        std::fs::write(&log_path, "Error: an older start's problem\n").unwrap();
        let d = openchef_daemon::Detached {
            exe: env!("CARGO_BIN_EXE_daemon-test-helper").into(),
            args: vec![
                "--fail".into(),
                "config.toml: invalid configuration:\n  - pools.api: needs a budget".into(),
            ],
            env: None,
            log_path,
            socket: paths.socket.clone(),
            timeout: Duration::from_secs(10),
        };
        let err = openchef_daemon::start_detached(&d)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("exited during start"), "{err}");
        assert!(
            err.contains("config.toml: invalid configuration:\n  - pools.api: needs a budget"),
            "{err}"
        );
        assert!(
            !err.contains("error: "),
            "the daemon's own prefix goes: {err}"
        );
        assert!(
            !err.contains("older start"),
            "only this start's output: {err}"
        );
    }

    /// A service over a fake agent that never runs: the chat methods need only the store.
    async fn chat_service(home: &std::path::Path) -> openchef_engine::service::Service {
        use openchef_engine::service::{Deps, Service};
        use openchef_engine::{Agent, Config, DynRuntime, Ordered, Runtimes};
        let store = openchef_store::Store::open(&home.join("state.db"))
            .await
            .unwrap();
        let mut runtimes: Runtimes = HashMap::new();
        runtimes.insert(
            "claude".into(),
            Arc::new(openchef_fake::FakeRuntime::new("claude", [])) as Arc<dyn DynRuntime>,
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
        let spec_for: openchef_engine::SpecFor =
            Arc::new(|_, _, _, _, _| Err("no tasks in this test".to_owned()));
        let engine = Config::new(store, runtimes, router, spec_for, home);
        Service::new(Deps {
            engine,
            event_dir: home.join("sessions"),
            default_permissions: None,
            on_fail: None,
            approval_timeout: None,
            chef_window: None,
            notify: None,
            tap: None,
            sandbox_check: None,
        })
        .unwrap()
    }

    /// D-067: `sandbox/check` answers whether this machine can sandbox, and why not.
    #[tokio::test(flavor = "multi_thread")]
    async fn sandbox_check_says_whether_and_why() {
        let (paths, _dir) = short_home();
        let methods =
            openchef_daemon::sandbox_check_methods(|| Err("no sandbox on this OS".into()));
        let r = start(methods, None, Some(paths)).await;
        let c = Client::dial(&r.paths.socket, "test").await.unwrap();
        let w = c.sandbox_check().await.unwrap();
        assert!(!w.supported);
        assert_eq!(w.reason.as_deref(), Some("no sandbox on this OS"));
        c.close();
    }

    /// #575: `clis/check` shakes hands with each ACP agent. One that hangs is reported
    /// once its wait is over, and the connection's other calls are answered meanwhile.
    #[tokio::test(flavor = "multi_thread")]
    async fn clis_check_holds_up_no_call_while_a_cli_hangs() {
        use openchef_config::acp_registry::{Agent as Registered, Found};
        let (paths, _dir) = short_home();
        let hanging = Found {
            agent: Registered {
                id: "hangs".into(),
                name: "Hangs".into(),
                version: "1".into(),
                commands: vec!["hangs".into()],
                args: vec!["--hang".into()],
            },
            path: env!("CARGO_BIN_EXE_daemon-test-helper").into(),
        };
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let started = Arc::new(std::sync::Mutex::new(Some(started_tx)));
        let check: openchef_daemon::ClisCheck = Arc::new(move || {
            let (found, started) = (hanging.clone(), Arc::clone(&started));
            Box::pin(async move {
                if let Some(tx) = started.lock().unwrap().take() {
                    tx.send(()).unwrap();
                }
                Ok(openchef_api::ClisCheckWire {
                    native: Vec::new(),
                    acp: openchef_daemon::check_acp(vec![found], Duration::from_secs(2)).await,
                    failed: Vec::new(),
                })
            })
        });
        let r = start(
            openchef_daemon::clis_check_methods(check),
            None,
            Some(paths),
        )
        .await;
        let c = Client::dial(&r.paths.socket, "test").await.unwrap();
        let mut checking = tokio::spawn(c.clis_check_apart());
        started_rx.await.unwrap();
        // The check is under way: another call on the same connection is answered first.
        tokio::select! {
            biased;
            s = c.status() => assert_eq!(s.unwrap().connections, 1),
            done = &mut checking => panic!("the check ended first: {done:?}"),
        }
        let got = checking.await.unwrap().unwrap();
        let [agent] = got.acp.as_slice() else {
            panic!("{got:?}");
        };
        assert_eq!(agent.id, "hangs");
        assert!(!agent.signed_in, "{agent:?}");
        assert!(
            agent
                .problem
                .as_deref()
                .is_some_and(|p| p.starts_with(openchef_config::NOT_ACP)),
            "{agent:?}"
        );
        c.close();
    }

    /// R7.O1: `chat/send` records the message, hands it to Chef and shows it to the
    /// conversation's watchers only; `chat/watch` returns what was said before it.
    #[tokio::test(flavor = "multi_thread")]
    async fn chat_send_list_get_and_watch() {
        use openchef_api::{ChatGetParams, ChatListParams, ChatSendParams, NOTIFY_CHAT_MESSAGE};
        let (paths, dir) = short_home();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let service = chat_service(dir.path()).await;
        let (said_tx, mut said_rx) = tokio::sync::mpsc::unbounded_channel();
        let on_said: openchef_daemon::OnSaid = Arc::new(move |said| {
            let tx = said_tx.clone();
            Box::pin(async move { tx.send(said).unwrap() })
        });
        let methods = openchef_daemon::chat_methods(openchef_daemon::Chat::new(service), on_said);
        let r = start(methods, None, Some(paths)).await;
        let send = |conversation: Option<i64>, text: &str| ChatSendParams {
            dir: project.display().to_string(),
            conversation,
            text: text.into(),
        };

        let user = Client::dial(&r.paths.socket, "test").await.unwrap();
        let first = user
            .chat_send(&send(None, "add a dark mode"))
            .await
            .unwrap();
        let conv = first.conversation.id;
        assert_eq!(first.message.role, "user");
        let to_chef = said_rx.recv().await.unwrap();
        assert_eq!(
            (to_chef.conversation, to_chef.text.as_str()),
            (conv, "add a dark mode")
        );
        let other = user.chat_send(&send(None, "another topic")).await.unwrap();
        assert_ne!(other.conversation.id, conv);

        let mut viewer = Client::dial(&r.paths.socket, "test").await.unwrap();
        let seen = viewer
            .chat_watch(&ChatGetParams {
                id: conv,
                limit: None,
            })
            .await
            .unwrap();
        assert_eq!(seen.messages.len(), 1, "what was said before the watch");
        user.chat_send(&send(Some(other.conversation.id), "not for the viewer"))
            .await
            .unwrap();
        user.chat_send(&send(Some(conv), "dark by default"))
            .await
            .unwrap();
        let n = tokio::time::timeout(Duration::from_secs(5), viewer.notification())
            .await
            .expect("no message")
            .unwrap();
        assert_eq!(n.method, NOTIFY_CHAT_MESSAGE);
        assert_eq!(n.params["text"], "dark by default", "only its conversation");

        let list = user
            .chat_list(&ChatListParams {
                dir: project.display().to_string(),
                limit: None,
            })
            .await
            .unwrap();
        let ids: Vec<i64> = list.conversations.iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            vec![conv, other.conversation.id],
            "last spoken in first"
        );
        let got = user
            .chat_get(&ChatGetParams {
                id: conv,
                limit: Some(1),
            })
            .await
            .unwrap();
        assert_eq!(got.messages.len(), 1);
        assert_eq!(got.messages[0].text, "dark by default");

        viewer.chat_unwatch(conv).await.unwrap();
        user.chat_send(&send(Some(conv), "after the unwatch"))
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(1500), viewer.notification())
                .await
                .is_err(),
            "no message after the unwatch"
        );
        assert!(
            user.chat_send(&send(None, "   ")).await.is_err(),
            "an empty message is refused"
        );
        user.close();
        viewer.close();
        r.shutdown.cancel();
        r.done.await.unwrap().unwrap();
    }

    /// #147: the user's choices travel on `chat/send`'s object and reach Chef checked;
    /// one outside its vocabulary is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn chat_send_carries_the_users_choices() {
        use openchef_api::{ChatChoices, ChatSendParams};
        let (paths, dir) = short_home();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let service = chat_service(dir.path()).await;
        let (said_tx, mut said_rx) = tokio::sync::mpsc::unbounded_channel();
        let on_said: openchef_daemon::OnSaid = Arc::new(move |said| {
            let tx = said_tx.clone();
            Box::pin(async move { tx.send(said).unwrap() })
        });
        let methods = openchef_daemon::chat_methods(openchef_daemon::Chat::new(service), on_said);
        let r = start(methods, None, Some(paths)).await;
        let user = Client::dial(&r.paths.socket, "test").await.unwrap();
        let send = ChatSendParams {
            dir: project.display().to_string(),
            conversation: None,
            text: "tidy up".into(),
        };
        let mut choices = ChatChoices {
            agent: Some("opus".into()),
            mode: Some("team".into()),
            importance: Some("high".into()),
            permission_mode: Some("plan".into()),
        };
        let opened = user.chat_send_choosing(&send, &choices).await.unwrap();
        assert_eq!(
            said_rx.recv().await.unwrap().choices.summary(),
            "agent opus, mode team, importance high, permissions plan"
        );
        // Kept with the conversation, for `--continue` and `/resume`.
        let got = user
            .chat_get(&openchef_api::ChatGetParams {
                id: opened.conversation.id,
                limit: None,
            })
            .await
            .unwrap();
        assert_eq!(got.conversation.choices, choices);
        choices.permission_mode = Some("yolo".into());
        assert!(user.chat_send_choosing(&send, &choices).await.is_err());
        user.close();
        r.shutdown.cancel();
        r.done.await.unwrap().unwrap();
    }
}
