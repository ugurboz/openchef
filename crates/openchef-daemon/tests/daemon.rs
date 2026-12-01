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
    use openchef_runtime::linerpc::{self, CODE_METHOD_NOT_FOUND};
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
            Err(openchef_api::Error::Rpc(linerpc::Error::Rpc { error, .. })) => {
                assert_eq!(error.code, CODE_METHOD_NOT_FOUND);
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

    /// D-048 (#45): every connection shows a token; a task's ask-only token may ask
    /// questions for that task and do nothing else, so an agent cannot settle its own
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
}
