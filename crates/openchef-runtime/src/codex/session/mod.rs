//! The Codex session actor (D-030). One Tokio task owns the thread's state: the running
//! turn, rate limits and file-change paths. Notifications, server requests, turn/start
//! responses and deadline signals reach it as messages; protocol calls that wait run on
//! their own tasks, so the actor never blocks.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use openchef_core::{Effort, PermissionMode};
use openchef_procs::{Process, Spec, Stderr};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::protocol::{RateLimitSnapshot, TokenBreakdown, TurnError};
use super::{CodexOptions, NAME};
use crate::linerpc::{self, Notification, Notifications, Peer, RpcError};
use crate::rawlog::{Dir, RawLog};
use crate::{
    Error, EventBody, Failure, FailureKind, SessionRef, SessionSpec, TurnEvents, TurnInput,
    TurnSender,
};

mod incoming;
mod process;
mod requests;
mod turn;

use process::{copy_stderr, request_handler, with_database_hint};
use requests::parse;

const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long Codex has to end a turn after it answered `turn/interrupt`.
const SETTLE: Duration = Duration::from_secs(3);
/// How long the app-server has after stdin's end, and again after SIGTERM.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// Ended turns whose ids are remembered; late notifications come from the last few.
const ENDED_KEPT: usize = 8;
pub(crate) const ASK_USER_TOOL: &str = "ask_user";
const CODE_INVALID_PARAMS: i64 = -32602;

enum Cmd {
    Turn {
        input: TurnInput,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<TurnEvents, Error>>,
    },
    Add {
        text: String,
        reply: oneshot::Sender<bool>,
    },
    Interrupt {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    Close {
        reply: oneshot::Sender<Result<(), Error>>,
    },
}

pub(crate) enum Internal {
    Started {
        turn: u64,
        result: Result<String, Error>,
    },
    Cancelled {
        turn: u64,
    },
    CancelSettled {
        turn: u64,
    },
    Denied {
        turn: u64,
    },
    Request {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    },
}

/// One turn (D-002 ordering through [`TurnSender`]).
pub(crate) struct TurnState {
    id: u64,
    codex_id: Option<String>,
    tx: TurnSender,
    started: Instant,
    want_schema: bool,
    final_text: String,
    usage_base: Option<TokenBreakdown>,
    usage_last: TokenBreakdown,
    /// The prompt of the turn's latest model call.
    context: Option<u64>,
    denials: u32,
    last_error: Option<TurnError>,
    /// Why OpenChef stopped the turn; wins over Codex's generic "interrupted", which
    /// races with it.
    stop: Option<FailureKind>,
    /// Turn-scoped notifications that arrived while the turn id was unknown. Replayed
    /// once it is known; those of other (stale) turns are then dropped.
    early: Vec<Notification>,
    /// Commands of earlier turns that still ran when this one began: stopping this turn
    /// leaves them.
    kept: HashSet<String>,
    done: CancellationToken,
    /// Ends the turn's approvals and questions: cancelled when the turn is stopped or
    /// ends, and with the process (a child of its token), as Claude's are (#704).
    perms: CancellationToken,
}

impl TurnState {
    fn usage(&self) -> crate::Usage {
        self.usage_base.map_or_else(crate::Usage::default, |base| {
            self.usage_last.minus(base).usage()
        })
    }
}

/// A turn whose `turn/start` call is still in flight.
struct Starting {
    turn: u64,
    rx: TurnEvents,
    cancel: CancellationToken,
    reply: oneshot::Sender<Result<TurnEvents, Error>>,
}

pub(crate) struct Actor {
    spec: SessionSpec,
    log: RawLog,
    peer: Peer,
    process: Option<Process>,
    pub(crate) session: SessionRef,
    efforts: Vec<Effort>,
    pub(crate) limits: RateLimitSnapshot,
    pub(crate) turn: Option<TurnState>,
    starting: Option<Starting>,
    /// Codex ids of the turns that ended, newest last: their late notifications belong
    /// to no turn (#203).
    ended: VecDeque<String>,
    items: HashMap<String, Vec<String>>,
    /// The commands that run now, by item id; one can outlive its turn.
    commands: HashSet<String>,
    closed: bool,
    next_turn: u64,
    internal_tx: mpsc::UnboundedSender<Internal>,
    internal_rx: mpsc::UnboundedReceiver<Internal>,
}

/// The handle the engine holds.
pub struct CodexSession {
    session: SessionRef,
    tx: mpsc::Sender<Cmd>,
}

impl std::fmt::Debug for CodexSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodexSession")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

fn start_error(message: impl Into<String>) -> Error {
    Error::Start {
        runtime: NAME,
        message: message.into(),
    }
}

fn protocol_error(reason: impl Into<String>) -> Error {
    Error::Protocol {
        runtime: NAME,
        reason: reason.into(),
        line: String::new(),
    }
}

fn call_error(e: linerpc::Error) -> Error {
    match e {
        linerpc::Error::Closed { .. } => Error::SessionClosed,
        other @ (linerpc::Error::Rpc { .. }
        | linerpc::Error::Cancelled { .. }
        | linerpc::Error::Decode { .. }
        | linerpc::Error::Write { .. }) => start_error(other.to_string()),
    }
}

async fn call<R: DeserializeOwned>(
    peer: &Peer,
    method: &str,
    params: Value,
    cancel: &CancellationToken,
) -> Result<R, Error> {
    match tokio::time::timeout(CALL_TIMEOUT, peer.call(method, params, cancel)).await {
        Ok(result) => result.map_err(call_error),
        Err(_) => Err(start_error(format!(
            "{method}: no response within {CALL_TIMEOUT:?}"
        ))),
    }
}

/// How the session starts: a new thread or a resumed one.
pub(crate) enum Thread {
    New,
    Resume(String),
}

/// Builds `thread/start` and `thread/resume` parameters. Every mode except plan uses
/// `workspace-write` with approvals routed to OpenChef (`untrusted`): the approver
/// applies the mode and the deny rules, so they hold even in bypass (§9.3). Inside
/// OpenChef's sandbox Codex's own cannot apply (sandboxes do not nest, D-032), so it
/// runs `danger-full-access` and OpenChef's sandbox is the boundary.
pub(crate) fn thread_params(spec: &SessionSpec, extra: &[(&str, Value)]) -> Value {
    params_for(spec, extra, cfg!(windows))
}

/// [`thread_params`] for the given OS, so every OS tests both cases. On Windows the
/// host sandbox is `unelevated` (D-086): `elevated` runs commands as another account
/// that cannot see per-user installs such as Python, and this setting wins over the
/// user's `config.toml`.
fn params_for(spec: &SessionSpec, extra: &[(&str, Value)], windows: bool) -> Value {
    let sandbox = if spec.confine.is_some() {
        "danger-full-access"
    } else if spec.mode == PermissionMode::Plan {
        "read-only"
    } else {
        "workspace-write"
    };
    let mut p = json!({
        "cwd": spec.dir.to_string_lossy(),
        "approvalPolicy": "untrusted",
        "sandbox": sandbox,
        "ephemeral": false,
    });
    if let Some(model) = &spec.model {
        p["model"] = json!(model);
    }
    if let Some(m) = &spec.ask_user {
        let mut server = json!({ "command": m.command.to_string_lossy(), "args": m.args });
        if let Some(t) = m.tool_timeout {
            server["tool_timeout_sec"] = json!(t.as_secs_f64());
        }
        if !m.env.is_empty() {
            let env: Map<String, Value> =
                m.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            server["env"] = Value::Object(env);
        }
        p["config"]["mcp_servers"] = json!({ m.name.clone(): server });
    }
    if windows && spec.confine.is_none() {
        p["config"]["windows"] = json!({ "sandbox": "unelevated" });
    }
    for (k, v) in extra {
        p[*k] = v.clone();
    }
    p
}

impl CodexSession {
    pub(crate) async fn begin(
        options: &CodexOptions,
        spec: SessionSpec,
        thread: Thread,
    ) -> Result<Self, Error> {
        let log = match &spec.log_path {
            Some(path) => RawLog::open(path)?,
            None => RawLog::discard(),
        };
        let process_spec = Spec {
            program: crate::program::start_program(super::NAME, &options.binary)?,
            args: options.args.iter().map(Into::into).collect(),
            dir: Some(spec.dir.clone()),
            env: spec.env.iter().map(|(k, v)| (k.into(), v.into())).collect(),
            stderr: Stderr::Piped,
        };
        let process_spec = spec.confined(process_spec).map_err(start_error)?;
        let mut process = tokio::task::spawn_blocking(move || Process::start(process_spec))
            .await
            .map_err(|e| start_error(format!("start task: {e}")))??;
        if let Err(e) = spec.spawned(process.identity()).await {
            drop(process.close().await);
            return Err(e);
        }
        let database_error = copy_stderr(process.take_stderr(), &log);
        let Some(stdout) = process.take_stdout() else {
            drop(process.close().await);
            return Err(start_error("app-server has no stdout"));
        };
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        let peer_cell: Arc<OnceLock<Peer>> = Arc::new(OnceLock::new());
        let handler = request_handler(internal_tx.clone(), Arc::clone(&peer_cell));
        let options_rpc = linerpc::Options {
            log: Some(log.clone()),
            handler: Some(handler),
            max_line: None,
            on_protocol_error: Some({
                let log = log.clone();
                Arc::new(move |_line: &[u8], err: &str| {
                    log.note(Dir::Note, &format!("codex: protocol error: {err}"));
                })
            }),
        };
        let (peer, notifications) = Peer::new(stdout, Arc::new(process.stdin()), options_rpc);
        let _set = peer_cell.set(peer.clone());
        let mut actor = Actor {
            spec,
            log,
            peer,
            process: Some(process),
            session: SessionRef {
                runtime: NAME.to_owned(),
                id: String::new(),
            },
            efforts: Vec::new(),
            limits: RateLimitSnapshot::default(),
            turn: None,
            starting: None,
            ended: VecDeque::new(),
            items: HashMap::new(),
            commands: HashSet::new(),
            closed: false,
            next_turn: 0,
            internal_tx,
            internal_rx,
        };
        if let Err(e) = actor.handshake(&options.client_version, thread).await {
            drop(actor.shutdown().await);
            if actor.spec.confine.is_none() {
                return Err(e);
            }
            return Err(with_database_hint(e, database_error).await);
        }
        let (tx, rx) = mpsc::channel(crate::SESSION_COMMANDS);
        let session = actor.session.clone();
        drop(tokio::spawn(actor.run(rx, notifications)));
        Ok(Self { session, tx })
    }

    pub(crate) fn session_ref(&self) -> &SessionRef {
        &self.session
    }

    pub(crate) async fn turn(
        &mut self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<TurnEvents, Error> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(Cmd::Turn {
                input,
                cancel,
                reply,
            })
            .await
            .map_err(|_| Error::SessionClosed)?;
        result.await.map_err(|_| Error::SessionClosed)?
    }

    pub(crate) async fn add(&mut self, text: &str) -> Result<bool, Error> {
        let (reply, result) = oneshot::channel();
        let text = text.to_owned();
        self.tx
            .send(Cmd::Add { text, reply })
            .await
            .map_err(|_| Error::SessionClosed)?;
        result.await.map_err(|_| Error::SessionClosed)
    }

    pub(crate) async fn interrupt(&mut self) -> Result<(), Error> {
        let (reply, result) = oneshot::channel();
        self.tx
            .send(Cmd::Interrupt { reply })
            .await
            .map_err(|_| Error::SessionClosed)?;
        result.await.map_err(|_| Error::SessionClosed)?
    }

    pub(crate) async fn close(self) -> Result<(), Error> {
        let (reply, result) = oneshot::channel();
        if self.tx.send(Cmd::Close { reply }).await.is_err() {
            return Ok(());
        }
        result.await.unwrap_or(Ok(()))
    }
}

impl Actor {
    /// Builds an actor over a peer without a process (replay tests).
    #[cfg(test)]
    pub(crate) fn detached(spec: SessionSpec) -> Self {
        struct Nowhere;
        impl linerpc::LineSink for Nowhere {
            fn send_line(&self, _: Vec<u8>) -> crate::BoxFuture<'static, std::io::Result<()>> {
                Box::pin(async { Ok(()) })
            }
        }
        let (peer, _notifications) = Peer::new(
            std::io::empty(),
            Arc::new(Nowhere),
            linerpc::Options::default(),
        );
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        Self {
            spec,
            log: RawLog::discard(),
            peer,
            process: None,
            session: SessionRef {
                runtime: NAME.to_owned(),
                id: String::new(),
            },
            efforts: Vec::new(),
            limits: RateLimitSnapshot::default(),
            turn: None,
            starting: None,
            ended: VecDeque::new(),
            items: HashMap::new(),
            commands: HashSet::new(),
            closed: false,
            next_turn: 0,
            internal_tx,
            internal_rx,
        }
    }

    async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>, mut notifications: Notifications) {
        let mut stream_open = true;
        loop {
            tokio::select! {
                biased;
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::Turn { input, cancel, reply }) => self.start_turn(&input, cancel, reply),
                    Some(Cmd::Add { text, reply }) => self.add(&text, reply),
                    Some(Cmd::Interrupt { reply }) => self.interrupt(reply),
                    Some(Cmd::Close { reply }) => {
                        drop(reply.send(self.shutdown().await));
                        return;
                    }
                    None => {
                        drop(self.shutdown().await);
                        return;
                    }
                },
                Some(msg) = self.internal_rx.recv() => self.handle(msg),
                n = notifications.recv(), if stream_open => {
                    if let Some(n) = n {
                        self.on_notification(&n);
                    } else {
                        stream_open = false;
                        self.gone();
                    }
                }
            }
        }
    }

    pub(crate) fn handle(&mut self, msg: Internal) {
        match msg {
            Internal::Started { turn, result } => self.started(turn, result),
            Internal::Cancelled { turn } => self.cancelled(turn),
            Internal::CancelSettled { turn } => {
                if let Some(t) = self.turn.as_ref().filter(|t| t.id == turn) {
                    let usage = t.usage();
                    let mut f = Failure::new(FailureKind::Timeout, "turn deadline reached");
                    f.usage = usage;
                    self.end_turn(EventBody::TurnFailed(f));
                    self.abandon();
                }
            }
            Internal::Denied { turn } => {
                if let Some(t) = self.turn.as_mut().filter(|t| t.id == turn) {
                    t.denials += 1;
                }
            }
            Internal::Request {
                method,
                params,
                reply,
            } => self.on_request(&method, &params, reply),
        }
    }

    // --- replay support --------------------------------------------------------------

    #[cfg(test)]
    pub(crate) fn open_turn(&mut self, want_schema: bool) -> TurnEvents {
        self.next_turn += 1;
        let (tx, rx) = TurnSender::new();
        self.turn = Some(TurnState {
            id: self.next_turn,
            codex_id: None,
            tx,
            started: Instant::now(),
            want_schema,
            final_text: String::new(),
            usage_base: None,
            usage_last: TokenBreakdown::default(),
            context: None,
            denials: 0,
            last_error: None,
            stop: None,
            early: Vec::new(),
            kept: HashSet::new(),
            done: CancellationToken::new(),
            perms: CancellationToken::new(),
        });
        rx
    }

    #[cfg(test)]
    pub(crate) fn file_items(&self) -> usize {
        self.items.len()
    }

    #[cfg(test)]
    pub(crate) fn set_turn_id(&mut self, codex_id: &str) {
        if let Some(turn) = self.turn.as_ref().map(|t| t.id) {
            self.adopt_turn_id(turn, codex_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use openchef_core::PermissionMode;
    use serde_json::{Value, json};

    use super::params_for;
    use super::process::cannot_open_database;
    use crate::{McpServer, SessionSpec};

    /// `codex app-server` 0.174's stderr when one of its databases (here `goals_1`)
    /// is missing and the top of `.codex` is read-only: a Windows `AppContainer` run
    /// of #290, with the user's directory shortened.
    const MISSING_GOALS_DB: &str = r"Error: failed to initialize sqlite state runtime under C:\Users\u\.codex: failed to initialize state runtime at C:\Users\u\.codex: failed to open goals DB at C:\Users\u\.codex\goals_1.sqlite: error returned from database: (code: 14) unable to open database file: error returned from database: (code: 14) unable to open database file: (code: 14) unable to open database file";

    #[test]
    fn a_database_codex_cannot_open_is_recognised() {
        assert!(cannot_open_database(MISSING_GOALS_DB));
        let state = MISSING_GOALS_DB.replace("goals DB", "state DB");
        assert!(cannot_open_database(&state.replace("goals_1", "state_5")));
    }

    #[test]
    fn other_stderr_lines_are_not_a_missing_database() {
        for line in [
            "",
            "WARN codex_core::shell_snapshot: Failed to create shell snapshot for powershell",
            // `codex exec` only warns about the state database and carries on.
            r"WARN codex_state::runtime: failed to open state db at C:\Users\u\.codex\state_5.sqlite: failed to open state DB at C:\Users\u\.codex\state_5.sqlite: error returned from database: (code: 14) unable to open database file",
            "Error: failed to initialize sqlite state runtime under /h/.codex: database is locked",
        ] {
            assert!(!cannot_open_database(line), "{line}");
        }
    }

    fn windows_sandbox(spec: &SessionSpec, windows: bool) -> Value {
        params_for(spec, &[], windows)["config"]["windows"]["sandbox"].clone()
    }

    #[test]
    fn windows_host_sandbox_is_unelevated() {
        let mut spec = super::super::replay_tests::spec();
        assert_eq!(windows_sandbox(&spec, true), json!("unelevated"));
        assert_eq!(windows_sandbox(&spec, false), Value::Null);
        spec.mode = PermissionMode::Plan;
        assert_eq!(windows_sandbox(&spec, true), json!("unelevated"));
    }

    #[test]
    fn confined_session_keeps_no_windows_sandbox() {
        let mut spec = super::super::replay_tests::spec();
        spec.confine = Some(Arc::new(Ok));
        let p = params_for(&spec, &[], true);
        assert_eq!(p["sandbox"], "danger-full-access");
        assert_eq!(p.get("config"), None, "{p}");
    }

    #[test]
    fn windows_sandbox_joins_mcp_servers() {
        let mut spec = super::super::replay_tests::spec();
        spec.ask_user = Some(McpServer {
            name: "openchef".into(),
            command: "/bin/openchef".into(),
            args: Vec::new(),
            env: Vec::new(),
            tool_timeout: None,
        });
        let config = &params_for(&spec, &[], true)["config"];
        assert_eq!(config["windows"]["sandbox"], "unelevated");
        assert_eq!(
            config["mcp_servers"]["openchef"]["command"],
            "/bin/openchef"
        );
        assert_eq!(params_for(&spec, &[], false)["config"].get("windows"), None);
    }
}
