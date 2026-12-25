//! The daemon's API server (§5, §12.3): the single-instance lock, the JSON-RPC API on a
//! local socket, and an orderly shutdown.
// The server runs on Unix and Windows; elsewhere the types stay so callers compile.
#![cfg_attr(
    not(any(unix, windows)),
    allow(dead_code, unused_imports, clippy::unused_async)
)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openchef_api::{
    CODE_INVALID_PARAMS, CODE_NOT_INITIALIZED, CODE_UNAUTHORIZED, CODE_VERSION_MISMATCH,
    InitializeParams, InitializeResult, METHOD_APPROVAL_ASK, METHOD_INITIALIZE, METHOD_STATUS,
    METHOD_STOP, Status, VERSION, rpc_error,
};

use crate::auth::{Grant, Tokens};
use openchef_config::Paths;
use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::{
    CODE_METHOD_NOT_FOUND, Handler, Options as PeerOptions, Peer, RpcError,
};
use serde_json::Value;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::{Error, Lock};

/// Bounds the shutdown work of `on_stop` (§5.4: graceful interrupt, then 10 s).
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);

/// The portable limit of a socket path (`sun_path` is 104 bytes on macOS, 108 on Linux
/// and Windows, including the terminating NUL).
const MAX_SOCKET_PATH: usize = 103;

/// One client connection, as a method handler sees it.
#[derive(Debug, Clone)]
pub struct Conn {
    id: u64,
    peer: Peer,
}

#[cfg(test)]
impl Conn {
    /// A connection over `peer`, for handlers' unit tests.
    pub(crate) fn for_test(id: u64, peer: Peer) -> Self {
        Self { id, peer }
    }
}

impl Conn {
    /// Identifies the connection within this daemon.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Fires when the client disconnects.
    #[must_use]
    pub fn closed(&self) -> CancellationToken {
        self.peer.closed()
    }

    /// Sends a server notification (e.g. `event/appended`) to this client.
    ///
    /// # Errors
    ///
    /// When the client is gone.
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), Error> {
        self.peer
            .notify(method, params)
            .await
            .map_err(|e| Error::Notify {
                id: self.id,
                reason: e.to_string(),
            })
    }
}

/// Handles one API method on one connection. `cancel` fires when the client goes.
pub type Method = Arc<
    dyn Fn(Conn, Value, CancellationToken) -> BoxFuture<'static, Result<Value, RpcError>>
        + Send
        + Sync,
>;

/// Runs once on shutdown, before connections close, to stop sessions gracefully.
pub type OnStop = Box<dyn FnOnce() -> BoxFuture<'static, Result<(), String>> + Send>;

/// What [`Init`] adds to the daemon.
#[derive(Default)]
pub struct Services {
    /// API methods, added to [`Options::methods`].
    pub methods: HashMap<String, Method>,
    /// Runs on shutdown before [`Options::on_stop`].
    pub on_stop: Option<OnStop>,
}

impl std::fmt::Debug for Services {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Services")
            .field("methods", &self.methods.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Builds the daemon's services once it holds the single-instance lock, so only one
/// daemon ever opens the state database or recovers earlier work (§5.3).
/// It gets this start's [`Tokens`], to hand each task's `ask_user` server its token.
pub type Init = Box<dyn FnOnce(Tokens) -> BoxFuture<'static, Result<Services, String>> + Send>;

/// How to run the daemon.
pub struct Options {
    /// Where everything lives.
    pub paths: Paths,
    /// The daemon's build version, reported to clients.
    pub version: String,
    /// API methods beyond `initialize`, `daemon/status` and `daemon/stop`.
    pub methods: HashMap<String, Method>,
    /// Bounded by [`STOP_TIMEOUT`].
    pub on_stop: Option<OnStop>,
    /// Runs after the lock is taken and before the socket opens.
    pub init: Option<Init>,
    /// Stops the daemon from outside (signals, tests).
    pub shutdown: CancellationToken,
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("paths", &self.paths)
            .field("version", &self.version)
            .field("methods", &self.methods.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// Connection bookkeeping: a small leaf value, never held across `.await` (D-030).
#[derive(Default)]
struct Registry {
    next: u64,
    open: HashMap<u64, openchef_api::transport::Connection>,
    /// What each initialized connection may do (D-048).
    initialized: HashMap<u64, Grant>,
}

struct Server {
    paths: Paths,
    version: String,
    started: OffsetDateTime,
    methods: HashMap<String, Method>,
    stop: CancellationToken,
    registry: Mutex<Registry>,
    tokens: Tokens,
}

impl Server {
    fn registry(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn status(&self) -> Status {
        Status {
            pid: std::process::id(),
            daemon_version: self.version.clone(),
            started_at: self.started,
            socket: self.paths.socket.clone(),
            home: self.paths.home.clone(),
            connections: self.registry().open.len(),
        }
    }

    fn handle(
        self: &Arc<Self>,
        conn: Conn,
        method: &str,
        params: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<Value, RpcError>> {
        let ready = |r: Result<Value, RpcError>| -> BoxFuture<'static, Result<Value, RpcError>> {
            Box::pin(async move { r })
        };
        if method == METHOD_INITIALIZE {
            return ready(self.initialize(conn.id, params));
        }
        let grant = self.registry().initialized.get(&conn.id).cloned();
        let Some(grant) = grant else {
            return ready(Err(rpc_error(
                CODE_NOT_INITIALIZED,
                format!("call {METHOD_INITIALIZE} first"),
            )));
        };
        if let Err(e) = allowed(&grant, method, &params) {
            return ready(Err(e));
        }
        match method {
            METHOD_STATUS => ready(
                serde_json::to_value(self.status()).map_err(|e| RpcError::server(e.to_string())),
            ),
            METHOD_STOP => {
                self.stop.cancel();
                ready(Ok(Value::Object(serde_json::Map::new())))
            }
            other => match self.methods.get(other) {
                Some(m) => m(conn, params, cancel),
                None => ready(Err(rpc_error(
                    CODE_METHOD_NOT_FOUND,
                    format!("unknown method {other:?}"),
                ))),
            },
        }
    }

    fn initialize(&self, id: u64, params: Value) -> Result<Value, RpcError> {
        let p: InitializeParams = serde_json::from_value(params)
            .map_err(|e| rpc_error(CODE_INVALID_PARAMS, format!("initialize: {e}")))?;
        if p.version != VERSION {
            return Err(rpc_error(
                CODE_VERSION_MISMATCH,
                format!("daemon speaks {VERSION}, client {}", p.version),
            ));
        }
        let grant = p
            .token
            .as_deref()
            .and_then(|t| self.tokens.grant(t))
            .ok_or_else(|| {
                rpc_error(
                    CODE_UNAUTHORIZED,
                    "missing or wrong token: only the user who started the daemon can use it (restart the daemon if it was upgraded)".to_owned(),
                )
            })?;
        drop(self.registry().initialized.insert(id, grant));
        let result = InitializeResult {
            version: VERSION.to_owned(),
            daemon_version: self.version.clone(),
            pid: std::process::id(),
        };
        serde_json::to_value(result).map_err(|e| RpcError::server(e.to_string()))
    }

    /// Registers an accepted stream and wires its handler.
    #[cfg(any(unix, windows))]
    fn adopt(self: &Arc<Self>, stream: openchef_api::transport::Stream) {
        let id = {
            let mut r = self.registry();
            r.next += 1;
            r.next
        };
        // The peer starts dispatching before `from_stream` returns, so a request can
        // arrive before the peer is known; its handler waits for it.
        let (ready_tx, ready_rx) = tokio::sync::watch::channel::<Option<Peer>>(None);
        let handler: Handler = {
            let server = Arc::clone(self);
            Arc::new(move |method, params, cancel| {
                let (server, mut ready) = (Arc::clone(&server), ready_rx.clone());
                Box::pin(async move {
                    let peer = tokio::select! {
                        got = ready.wait_for(Option::is_some) => match got {
                            Ok(p) => p.clone(),
                            Err(_) => None,
                        },
                        () = cancel.cancelled() => None,
                    };
                    let Some(peer) = peer else {
                        return Err(RpcError::server("connection closed before it was ready"));
                    };
                    server
                        .handle(Conn { id, peer }, &method, params, cancel)
                        .await
                })
            })
        };
        let options = PeerOptions {
            handler: Some(handler),
            ..PeerOptions::default()
        };
        let connection = match openchef_api::transport::from_stream(stream, options) {
            Ok(c) => c,
            Err(e) => return eprintln_note(&format!("daemon: open connection: {e}")),
        };
        // No receiver left only means no request arrived yet; the peer is kept anyway.
        let _ready = ready_tx.send(Some(connection.peer.clone()));
        let closed = connection.peer.closed();
        drop(self.registry().open.insert(id, connection));
        let server = Arc::clone(self);
        drop(tokio::spawn(async move {
            closed.cancelled().await;
            drop(ready_tx); // kept until the connection ends, so late handlers see the peer
            server.drop_conn(id);
        }));
    }

    fn drop_conn(&self, id: u64) {
        let mut r = self.registry();
        drop(r.initialized.remove(&id));
        if let Some(c) = r.open.remove(&id) {
            c.shutdown();
        }
    }
}

/// Whether a connection with `grant` may call `method`: the user anything, a task's
/// `ask_user` server only `approval/ask` for that task (D-048, #45).
fn allowed(grant: &Grant, method: &str, params: &Value) -> Result<(), RpcError> {
    match grant {
        Grant::User => Ok(()),
        Grant::Chef if method == openchef_api::METHOD_CHEF_ACT => Ok(()),
        Grant::Chef => Err(rpc_error(
            CODE_UNAUTHORIZED,
            format!("Chef's connection may only use its tools, not call {method}"),
        )),
        Grant::Ask(task) => {
            let asks_own = method == METHOD_APPROVAL_ASK
                && params.get("task").and_then(Value::as_str) == Some(task.as_str());
            if asks_own {
                Ok(())
            } else {
                Err(rpc_error(
                    CODE_UNAUTHORIZED,
                    format!(
                        "this connection may only ask questions for task {task}, not call {method}"
                    ),
                ))
            }
        }
    }
}

/// Operational messages go to the daemon log (its stderr is redirected there).
fn eprintln_note(message: &str) {
    use std::io::Write as _;
    // The log is best effort: a failed write must not take the daemon down.
    let _logged = writeln!(std::io::stderr(), "{message}");
}

/// Starts the daemon and serves until `shutdown` fires or a client calls `daemon/stop`.
///
/// # Errors
///
/// [`Error::Running`] when another daemon holds the lock; set-up failures.
pub async fn run(options: Options) -> Result<(), Error> {
    let Options {
        paths,
        version,
        mut methods,
        on_stop,
        init,
        shutdown,
    } = options;
    std::fs::create_dir_all(&paths.home)
        .map_err(|e| Error::io(format!("create {}", paths.home.display()), e))?;
    let socket_len = paths.socket.as_os_str().len();
    if socket_len > MAX_SOCKET_PATH {
        return Err(Error::SocketPathTooLong {
            path: paths.socket.clone(),
            len: socket_len,
            max: MAX_SOCKET_PATH,
        });
    }
    let mut lock = Lock::acquire(&paths.lock)?;
    // Holding the lock: this start's secret replaces the last daemon's token.
    let tokens = match Tokens::generate().and_then(|t| {
        t.write_user(&paths.token)?;
        Ok(t)
    }) {
        Ok(t) => t,
        Err(e) => {
            drop(lock.release()); // the token failure is the error that matters
            return Err(e);
        }
    };
    let on_stop = match init {
        None => on_stop,
        Some(init) => match init(tokens.clone()).await {
            Ok(services) => {
                methods.extend(services.methods);
                chain(services.on_stop, on_stop)
            }
            Err(e) => {
                let released = lock.release();
                drop(released); // the init failure is the error that matters
                return Err(Error::Init(e));
            }
        },
    };
    let served = serve(paths, version, methods, on_stop, shutdown, tokens).await;
    let released = lock.release();
    served.and(released)
}

/// Runs `first`, then `second`, keeping the first error.
fn chain(first: Option<OnStop>, second: Option<OnStop>) -> Option<OnStop> {
    match (first, second) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) => Some(Box::new(move || {
            Box::pin(async move {
                let first = a().await;
                let second = b().await;
                first.and(second)
            })
        })),
    }
}

/// Opens the socket, for its owner alone.
#[cfg(any(unix, windows))]
fn listen(paths: &Paths) -> Result<listener::Listener, Error> {
    // Holding the lock, any socket file left behind belongs to a dead daemon. A bind
    // over it would fail (EADDRINUSE, WSAEADDRINUSE).
    match std::fs::remove_file(&paths.socket) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::io("remove stale socket", e)),
    }
    // The socket accepts connections as soon as it is bound, before the file's own
    // permissions can be tightened. Its directory makes it born owner-only: mode 0700
    // on Unix; on Windows inheritable owner-only ACEs, because a directory ACL alone
    // does not protect the file (S3 Part C).
    if let Some(dir) = paths.socket.parent() {
        openchef_sandbox::restrict_dir_to_owner(dir)
            .map_err(|e| Error::io("restrict socket directory", std::io::Error::other(e)))?;
    }
    let listener = listener::Listener::bind(&paths.socket)
        .map_err(|e| Error::io(format!("listen on {}", paths.socket.display()), e))?;
    // Mode 0600 on Unix; on Windows a protected DACL for the current user alone, which
    // also drops the SYSTEM ACE the file inherited.
    openchef_sandbox::restrict_to_owner(&paths.socket)
        .map_err(|e| Error::io("restrict socket", std::io::Error::other(e)))?;
    Ok(listener)
}

#[cfg(any(unix, windows))]
async fn serve(
    paths: Paths,
    version: String,
    methods: HashMap<String, Method>,
    on_stop: Option<OnStop>,
    shutdown: CancellationToken,
    tokens: Tokens,
) -> Result<(), Error> {
    let mut listener = match listen(&paths) {
        Ok(listener) => listener,
        Err(e) => {
            // The sessions started already: they stop as on any shutdown. The socket is
            // the error that matters.
            drop(stop_sessions(on_stop).await);
            return Err(e);
        }
    };
    let stop = shutdown.child_token();
    let server = Arc::new(Server {
        paths,
        version,
        started: OffsetDateTime::now_utc(),
        methods,
        stop: stop.clone(),
        registry: Mutex::new(Registry::default()),
        tokens,
    });
    eprintln_note(&format!(
        "daemon started: pid {} socket {}",
        std::process::id(),
        server.paths.socket.display()
    ));
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok(stream) => server.adopt(stream),
                Err(e) if accept_error_is_transient(&e) => {
                    eprintln_note(&format!("daemon: accept: {e}; retrying"));
                    // Backs off so a lasting shortage (EMFILE) does not spin the loop.
                    tokio::select! {
                        () = stop.cancelled() => break,
                        () = tokio::time::sleep(ACCEPT_RETRY) => {}
                    }
                }
                Err(e) => {
                    eprintln_note(&format!("daemon: accept: {e}; stopping"));
                    break;
                }
            },
        }
    }
    listener.close().await;
    shutdown_server(&server, on_stop).await
}

/// How long accepting waits after a transient error before it tries again.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// `accept` error codes that come from a resource the system frees again, not from a
/// broken listener: ENFILE, EMFILE, ENOMEM, ENOBUFS, EPROTO.
#[cfg(any(target_os = "linux", target_os = "android"))]
const TRANSIENT_ACCEPT_CODES: &[i32] = &[23, 24, 12, 105, 71];
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
const TRANSIENT_ACCEPT_CODES: &[i32] = &[23, 24, 12, 55, 100];
/// WSAEMFILE, WSAENOBUFS.
#[cfg(windows)]
const TRANSIENT_ACCEPT_CODES: &[i32] = &[10024, 10055];
#[cfg(not(any(unix, windows)))]
const TRANSIENT_ACCEPT_CODES: &[i32] = &[];

/// Whether an `accept` error concerns one connection (the client went away) or a
/// shortage the system recovers from (file descriptors, buffers), rather than the
/// listening socket itself. Only a broken listener may end the daemon: ending it on a
/// transient error would stop every task.
fn accept_error_is_transient(e: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        e.kind(),
        ErrorKind::ConnectionAborted
            | ErrorKind::ConnectionReset
            | ErrorKind::Interrupted
            | ErrorKind::WouldBlock
            | ErrorKind::TimedOut
            | ErrorKind::OutOfMemory
    ) || e
        .raw_os_error()
        .is_some_and(|code| TRANSIENT_ACCEPT_CODES.contains(&code))
}

/// The listening socket. Only accepting differs per OS; the accepted connections are
/// the same blocking streams on both ([`openchef_api::transport::Stream`]).
#[cfg(unix)]
mod listener {
    use std::io;
    use std::path::Path;

    use openchef_api::transport::Stream;

    pub(super) struct Listener(tokio::net::UnixListener);

    impl Listener {
        pub(super) fn bind(path: &Path) -> io::Result<Self> {
            tokio::net::UnixListener::bind(path).map(Self)
        }

        /// The next connection. A stream that cannot be converted is logged and
        /// skipped; only a failing listener ends the loop.
        pub(super) async fn accept(&mut self) -> io::Result<Stream> {
            loop {
                let (stream, _) = self.0.accept().await?;
                match stream.into_std() {
                    Ok(stream) => return Ok(stream),
                    Err(e) => super::eprintln_note(&format!("daemon: accept: {e}")),
                }
            }
        }

        /// Stops listening.
        #[expect(
            clippy::unused_async,
            reason = "same signature as the Windows listener, whose close blocks"
        )]
        pub(super) async fn close(self) {
            drop(self);
        }
    }
}

/// tokio cannot poll an `AF_UNIX` socket on Windows, so a dedicated thread accepts and
/// hands each connection over a channel. Closing wakes the blocked `accept` with a
/// connection of its own and joins the thread, so the socket is closed before its file
/// is removed.
#[cfg(windows)]
mod listener {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    use openchef_api::transport::Stream;
    use tokio::sync::mpsc;

    /// Accepted connections not yet adopted; the thread waits while it is full.
    const BACKLOG: usize = 16;

    pub(super) struct Listener {
        accepted: mpsc::Receiver<io::Result<Stream>>,
        closing: Arc<AtomicBool>,
        path: PathBuf,
        thread: Option<JoinHandle<()>>,
    }

    impl Listener {
        pub(super) fn bind(path: &Path) -> io::Result<Self> {
            let socket = uds_windows::UnixListener::bind(path)?;
            let (tx, accepted) = mpsc::channel(BACKLOG);
            let closing = Arc::new(AtomicBool::new(false));
            let thread = {
                let closing = Arc::clone(&closing);
                std::thread::Builder::new()
                    .name("openchef-daemon-accept".to_owned())
                    .spawn(move || accept_loop(&socket, &tx, &closing))?
            };
            Ok(Self {
                accepted,
                closing,
                path: path.to_path_buf(),
                thread: Some(thread),
            })
        }

        pub(super) async fn accept(&mut self) -> io::Result<Stream> {
            self.accepted
                .recv()
                .await
                .unwrap_or_else(|| Err(io::Error::other("accept thread ended")))
        }

        /// Stops listening and waits until the socket is closed. The wake-up connect
        /// and the join block, so they run on the blocking pool, not on a runtime
        /// worker.
        pub(super) async fn close(mut self) {
            self.closing.store(true, Ordering::SeqCst);
            // Closing the channel first unblocks a thread waiting on a full backlog.
            self.accepted.close();
            let path = self.path.clone();
            let thread = self.thread.take();
            let joined = tokio::task::spawn_blocking(move || {
                // The wake-up connection fails only when the thread has already ended
                // (an accept error); either way it is about to exit.
                drop(Stream::connect(&path));
                if let Some(thread) = thread {
                    // A panicked accept thread leaves nothing to clean up.
                    drop(thread.join());
                }
            })
            .await;
            if let Err(e) = joined {
                super::eprintln_note(&format!("daemon: close listener: {e}"));
            }
        }
    }

    fn accept_loop(
        socket: &uds_windows::UnixListener,
        tx: &mpsc::Sender<io::Result<Stream>>,
        closing: &AtomicBool,
    ) {
        loop {
            let accepted = socket.accept().map(|(stream, _)| stream);
            if closing.load(Ordering::SeqCst) {
                return;
            }
            match accepted {
                Err(e) if super::accept_error_is_transient(&e) => {
                    super::eprintln_note(&format!("daemon: accept: {e}; retrying"));
                    // Backs off so a lasting shortage does not spin the thread.
                    std::thread::sleep(super::ACCEPT_RETRY);
                }
                Err(e) => {
                    // A broken listener: hand the error over and end the thread. A closed
                    // channel means the server is already stopping, so it needs no report.
                    drop(tx.blocking_send(Err(e)));
                    return;
                }
                Ok(stream) => {
                    if tx.blocking_send(Ok(stream)).is_err() {
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
async fn serve(
    paths: Paths,
    _version: String,
    _methods: HashMap<String, Method>,
    _on_stop: Option<OnStop>,
    _shutdown: CancellationToken,
    _tokens: Tokens,
) -> Result<(), Error> {
    drop(paths);
    Err(Error::Unsupported)
}

/// Lets `on_stop` stop the sessions, for [`STOP_TIMEOUT`] at most.
#[cfg(any(unix, windows))]
async fn stop_sessions(on_stop: Option<OnStop>) -> Result<(), Error> {
    let Some(stop) = on_stop else {
        return Ok(());
    };
    match tokio::time::timeout(STOP_TIMEOUT, stop()).await {
        Ok(stopped) => stopped.map_err(Error::Stop),
        Err(_) => Err(Error::Stop(format!(
            "sessions did not stop within {STOP_TIMEOUT:?}"
        ))),
    }
}

/// Lets `on_stop` stop the sessions, closes every connection and removes the socket
/// (§5.4).
#[cfg(any(unix, windows))]
async fn shutdown_server(server: &Arc<Server>, on_stop: Option<OnStop>) -> Result<(), Error> {
    eprintln_note("daemon stopping");
    let mut result = stop_sessions(on_stop).await;
    let ids: Vec<u64> = server.registry().open.keys().copied().collect();
    for id in ids {
        server.drop_conn(id);
    }
    match std::fs::remove_file(&server.paths.socket) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => result = result.and(Err(Error::io("remove socket", e))),
    }
    eprintln_note("daemon stopped");
    result
}

#[cfg(test)]
mod tests {
    use std::io::{Error as IoError, ErrorKind};

    use super::accept_error_is_transient;

    #[test]
    fn a_connection_that_went_away_does_not_stop_the_accept_loop() {
        for kind in [
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::Interrupted,
            ErrorKind::WouldBlock,
        ] {
            assert!(accept_error_is_transient(&IoError::from(kind)), "{kind:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn running_out_of_file_descriptors_does_not_stop_the_accept_loop() {
        // EMFILE and ENFILE have the same numbers on Linux and macOS.
        for code in [24, 23] {
            assert!(
                accept_error_is_transient(&IoError::from_raw_os_error(code)),
                "errno {code}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn running_out_of_sockets_does_not_stop_the_accept_loop() {
        // WSAEMFILE, WSAENOBUFS.
        for code in [10024, 10055] {
            assert!(
                accept_error_is_transient(&IoError::from_raw_os_error(code)),
                "WSA error {code}"
            );
        }
    }

    #[test]
    fn a_broken_listener_stops_the_accept_loop() {
        for kind in [
            ErrorKind::InvalidInput,
            ErrorKind::PermissionDenied,
            ErrorKind::Other,
        ] {
            assert!(!accept_error_is_transient(&IoError::from(kind)), "{kind:?}");
        }
    }
}
