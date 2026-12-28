//! The ACP session actor (D-030). One Tokio task owns the session: its process
//! generations, the running turn and its pending permission requests. Notifications,
//! permission requests, prompt results and timers reach it as messages; every protocol
//! call that waits runs on its own task.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use openchef_procs::Process;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::Cli;
use super::protocol::{PromptResult, Update};
use crate::linerpc::{Peer, RpcError};
use crate::mcpfile::{McpFile, mcp_dir};
use crate::rawlog::RawLog;
use crate::schema::{self, Schema};
use crate::{
    Error, EventBody, Failure, FailureKind, SessionRef, SessionSpec, TurnEvents, TurnInput,
    TurnSender, Usage,
};

mod incoming;
mod process;
mod requests;
mod turn;

const CALL_TIMEOUT: Duration = Duration::from_secs(90); // session/new starts a language server
const BARRIER_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_WAIT: Duration = Duration::from_secs(2);
const STDERR_TAIL: usize = 2 << 10;
const CODE_INVALID_PARAMS: i64 = -32602;

/// How often one turn goes on after a refusal ended it, before it fails.
const MAX_RESUMES_AFTER_REFUSAL: u32 = 5;

/// How often one turn is asked again for an answer that satisfies its schema. Not once:
/// agy ends a turn whose command was refused with no answer at all, and that one is not
/// yet a try at the JSON.
const MAX_REPAIRS: u32 = 2;

/// The prompt that continues a turn a refusal ended.
fn after_refusal(reason: &str) -> String {
    let reason = if reason.trim().is_empty() {
        "no reason given"
    } else {
        reason.trim()
    };
    format!(
        "OpenChef refused your last tool call ({reason}). Continue the task without it; \
         do not repeat the same call."
    )
}

/// Numbers the MCP config files this process writes, so sessions never share one.
static NEXT_CONFIG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

enum Cmd {
    Turn {
        input: TurnInput,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<TurnEvents, Error>>,
    },
    Interrupt {
        reply: oneshot::Sender<Result<(), Error>>,
    },
    Close {
        reply: oneshot::Sender<Result<(), Error>>,
    },
}

/// How a `session/prompt` call ended.
pub(crate) enum Prompted {
    Answered(PromptResult),
    /// The call failed; `kind` as [`failure_of`] tells it, `None` for an error the CLI
    /// answered with.
    Failed {
        message: String,
        kind: Option<FailureKind>,
    },
}

pub(crate) enum Internal {
    Update {
        generation: u64,
        params: Value,
    },
    Routed {
        generation: u64,
    },
    Permission {
        generation: u64,
        params: Value,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    },
    Denied {
        turn: u64,
        /// The tool call refused.
        call: String,
        /// What OpenChef told the agent.
        message: String,
    },
    PromptDone {
        turn: u64,
        prompted: Prompted,
    },
    TurnCancelled {
        turn: u64,
    },
    InterruptExpired {
        turn: u64,
    },
    KillExpired {
        turn: u64,
    },
}

/// One ACP server process. A session replaces it after a crash or a kill and continues
/// with `session/load`.
pub(crate) struct Generation {
    peer: Peer,
    process: Option<Arc<Process>>,
    stderr: Arc<Mutex<String>>,
    /// Fires when stderr reached EOF, so a crash report has the CLI's last words.
    stderr_done: CancellationToken,
    /// `session/load` is replaying history: the forwarder drops updates (D-016).
    loading: Arc<AtomicBool>,
    killed: bool,
    routed: bool,
}

pub(crate) struct TurnState {
    id: u64,
    generation: u64,
    tx: TurnSender,
    started: Instant,
    stop: Option<FailureKind>,
    /// Agent text since the last tool call: the final answer.
    text: String,
    tools: HashSet<String>,
    results: HashSet<String>,
    /// The tool calls, as told so far (D-107).
    calls: HashMap<String, Update>,
    /// The tool calls OpenChef refused, with the reason.
    refused_calls: HashMap<String, String>,
    denials: u32,
    /// The reason of the last request OpenChef refused in this turn, until the turn
    /// goes on after it.
    refused: Option<String>,
    /// How often this turn went on after a refusal ended it.
    resumed_after_refusal: u32,
    /// The session's cost (USD) when the turn started (D-093).
    cost_base: f64,
    usage: Usage,
    schema: Option<Schema>,
    /// How often it was asked again for an answer that satisfies `schema`.
    repairs: u32,
    interrupting: bool,
    /// Cancelled on interrupt and at the end: pending approvals answer "cancelled".
    perms: CancellationToken,
    done: CancellationToken,
    waiters: Vec<oneshot::Sender<Result<(), Error>>>,
}

pub(crate) struct Actor {
    cli: Arc<Cli>,
    /// OpenChef's MCP server for a CLI that reads it from a config file (OpenCode).
    mcp_config: Option<McpFile>,
    spec: SessionSpec,
    log: RawLog,
    pub(crate) session: SessionRef,
    generations: HashMap<u64, Generation>,
    current: Option<u64>,
    next_generation: u64,
    respawn: bool,
    closed: bool,
    model: Option<String>,
    pub(crate) turn: Option<TurnState>,
    next_turn: u64,
    /// The session's cost so far in USD, from `usage_update` (OpenCode); ACP reports
    /// it for the whole session, so a turn's cost is the change over the turn.
    cost: f64,
    life: CancellationToken,
    internal_tx: mpsc::UnboundedSender<Internal>,
    pub(crate) internal_rx: mpsc::UnboundedReceiver<Internal>,
}

/// The handle the engine holds.
pub struct AcpSession {
    session: SessionRef,
    tx: mpsc::Sender<Cmd>,
}

impl std::fmt::Debug for AcpSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpSession")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

fn lock(m: &Mutex<String>) -> std::sync::MutexGuard<'_, String> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AcpSession {
    pub(crate) async fn begin(
        cli: Arc<Cli>,
        spec: SessionSpec,
        id: Option<String>,
    ) -> Result<Self, Error> {
        let log = match &spec.log_path {
            Some(path) => RawLog::open(path)?,
            None => RawLog::discard(),
        };
        let session = SessionRef {
            runtime: cli.name().to_owned(),
            id: id.unwrap_or_default(),
        };
        let mut actor = Actor::new(cli, spec, log, session);
        if let Err(e) = actor.write_mcp_config() {
            drop(actor.shutdown().await);
            return Err(e);
        }
        if let Err(e) = actor.start().await {
            drop(actor.shutdown().await);
            return Err(e);
        }
        let (tx, rx) = mpsc::channel(crate::SESSION_COMMANDS);
        let session = actor.session.clone();
        drop(tokio::spawn(actor.run(rx)));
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

    /// Returns once the turn has ended.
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
    pub(crate) fn new(cli: Arc<Cli>, spec: SessionSpec, log: RawLog, session: SessionRef) -> Self {
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        Self {
            cli,
            mcp_config: None,
            spec,
            log,
            session,
            generations: HashMap::new(),
            current: None,
            next_generation: 0,
            respawn: false,
            closed: false,
            model: None,
            turn: None,
            next_turn: 0,
            cost: 0.0,
            life: CancellationToken::new(),
            internal_tx,
            internal_rx,
        }
    }

    /// Writes OpenChef's MCP server to a private config file, for a CLI that takes it
    /// there rather than in `session/new` (OpenCode: only its config can keep the tools
    /// out of its code mode, D-090).
    fn write_mcp_config(&mut self) -> Result<(), Error> {
        let name = self.cli.name();
        let Some(content) = self
            .spec
            .ask_user
            .as_ref()
            .and_then(|server| self.cli.mcp_config(server))
        else {
            return Ok(());
        };
        let file = format!(
            "{name}-mcp-{}-{}.json",
            std::process::id(),
            NEXT_CONFIG.fetch_add(1, Ordering::Relaxed)
        );
        let path = mcp_dir(name, &self.spec)?.join(file);
        self.mcp_config = Some(McpFile::write(name, path, &content)?);
        Ok(())
    }

    fn ask_user_name(&self) -> Option<&str> {
        self.spec.ask_user.as_ref().map(|m| m.name.as_str())
    }

    // --- the actor loop ------------------------------------------------------------

    async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>) {
        loop {
            tokio::select! {
                biased;
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::Turn { input, cancel, reply }) => {
                        let result = self.start_turn(&input, cancel).await;
                        drop(reply.send(result));
                    }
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
            }
        }
    }

    pub(crate) fn handle(&mut self, msg: Internal) {
        match msg {
            Internal::Update { generation, params } => self.on_update(generation, &params),
            Internal::Routed { generation } => {
                if let Some(g) = self.generations.get_mut(&generation) {
                    g.routed = true;
                }
                if self.current == Some(generation) && !self.closed {
                    self.respawn = true; // an unexpected exit is recovered on the next turn
                }
                self.drop_ended();
            }
            Internal::Permission {
                generation,
                params,
                cancel,
                reply,
            } => self.on_permission(generation, &params, &cancel, reply),
            Internal::Denied {
                turn,
                call,
                message,
            } => {
                if let Some(t) = self.turn.as_mut().filter(|t| t.id == turn) {
                    t.denials += 1;
                    drop(t.refused_calls.insert(call, message.clone()));
                    t.refused = Some(message);
                }
            }
            Internal::PromptDone { turn, prompted } => self.prompt_done(turn, prompted),
            Internal::TurnCancelled { turn } => {
                if let Some(t) = self.turn.as_mut().filter(|t| t.id == turn) {
                    t.stop.get_or_insert(FailureKind::Timeout);
                    self.begin_interrupt(self.cli.interrupt_wait());
                }
            }
            Internal::InterruptExpired { turn } => {
                if let Some(generation) = self
                    .turn
                    .as_ref()
                    .filter(|t| t.id == turn)
                    .map(|t| t.generation)
                {
                    // The pending prompt then fails with "closed" and ends the turn; if
                    // even that does not happen, KillExpired does.
                    self.kill(generation);
                    self.after(self.cli.close_wait(), Internal::KillExpired { turn });
                }
            }
            Internal::KillExpired { turn } => {
                if let Some(t) = self.turn.as_ref().filter(|t| t.id == turn) {
                    let kind = t.stop.unwrap_or(FailureKind::Interrupted);
                    self.end_turn(EventBody::TurnFailed(Failure::new(
                        kind,
                        "turn did not stop after cancel; process killed",
                    )));
                }
            }
        }
    }

    fn after(&self, wait: Duration, msg: Internal) {
        let tx = self.internal_tx.clone();
        drop(tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            drop(tx.send(msg));
        }));
    }

    /// Waits until `done` holds or `deadline` passes, handling messages meanwhile.
    async fn wait_until(
        &mut self,
        deadline: tokio::time::Instant,
        done: impl Fn(&Self) -> bool,
    ) -> bool {
        loop {
            if done(self) {
                return true;
            }
            tokio::select! {
                msg = self.internal_rx.recv() => match msg {
                    Some(msg) => self.handle(msg),
                    None => return done(self),
                },
                () = tokio::time::sleep_until(deadline) => return done(self),
            }
        }
    }

    // --- replay support ------------------------------------------------------------

    /// The generations still kept (replay tests).
    #[cfg(test)]
    pub(crate) fn generation_ids(&self) -> Vec<u64> {
        self.generations.keys().copied().collect()
    }

    /// Adds a generation without a process (replay tests).
    #[cfg(test)]
    pub(crate) fn attach_detached(&mut self) -> u64 {
        struct Nowhere;
        impl crate::linerpc::LineSink for Nowhere {
            fn send_line(&self, _: Vec<u8>) -> crate::BoxFuture<'static, std::io::Result<()>> {
                Box::pin(async { Ok(()) })
            }
        }
        let (peer, _notifications) = Peer::new(
            std::io::empty(),
            Arc::new(Nowhere),
            crate::linerpc::Options::default(),
        );
        let generation = self.next_generation;
        self.next_generation += 1;
        drop(self.generations.insert(
            generation,
            Generation {
                peer,
                process: None,
                stderr: Arc::new(Mutex::new(String::new())),
                stderr_done: CancellationToken::new(),
                loading: Arc::new(AtomicBool::new(false)),
                killed: false,
                routed: false,
            },
        ));
        self.current = Some(generation);
        generation
    }

    #[cfg(test)]
    pub(crate) fn turn_id(&self) -> Option<u64> {
        self.turn.as_ref().map(|t| t.id)
    }
}

fn validate(schema: &Schema, text: &str) -> Result<Value, String> {
    let doc = schema::extract(text)?;
    schema.validate(&doc)?;
    Ok(doc)
}
