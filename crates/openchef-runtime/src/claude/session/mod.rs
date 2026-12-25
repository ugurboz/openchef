//! The Claude session actor (D-030). One Tokio task owns the session: its process
//! generations, the running turn, pending control requests and permission requests.
//! Reader and stderr threads, permission decisions and turn deadlines reach it as
//! messages. Operations that wait (initialize, interrupt, close) keep handling those
//! messages while they wait, so the actor never stalls on itself.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openchef_procs::{Process, StdinWriter};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::args::{mcp_config_json, mode_and_tools};
use super::protocol::{ControlResponse, permission_response};
use super::{ClaudeOptions, NAME};
use crate::mcpfile::{McpFile, mcp_dir};
use crate::rawlog::RawLog;
use crate::{
    Decision, Error, FailureKind, QuotaSignal, SessionRef, SessionSpec, TurnEvents, TurnInput,
    TurnSender,
};

mod incoming;
mod process;
mod requests;
mod turn;

const MAX_LINE: usize = 64 << 20;
const STDERR_TAIL: usize = 2 << 10;
const EXIT_WAIT: Duration = Duration::from_secs(2);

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
    Line {
        generation: u64,
        line: Value,
    },
    Gone {
        generation: u64,
    },
    Decided {
        generation: u64,
        request_id: String,
        input: Value,
        decision: Decision,
    },
    TurnCancelled {
        turn: u64,
    },
}

/// One Claude process. A session replaces it for a new output schema (D-011), after
/// killing a turn that would not stop (D-009, D-012) and after an unexpected exit; the
/// replacement continues the conversation with `--resume`.
pub(crate) struct Generation {
    process: Option<Arc<Process>>,
    stdin: Option<StdinWriter>,
    stderr: Arc<Mutex<String>>,
    written: u32,
    results: u32,
    done: bool,
    killed: bool,
    perms: HashMap<String, CancellationToken>,
}

impl Generation {
    pub(crate) fn detached() -> Self {
        Self {
            process: None,
            stdin: None,
            stderr: Arc::new(Mutex::new(String::new())),
            written: 0,
            results: 0,
            done: false,
            killed: false,
            perms: HashMap::new(),
        }
    }
}

pub(crate) struct TurnState {
    id: u64,
    generation: u64,
    /// `result_index` of the result that ends this turn (D-009).
    ordinal: u32,
    tx: TurnSender,
    stop: Option<FailureKind>,
    tools: HashSet<String>,
    skip: HashSet<String>,
    /// The messages added to the turn that Claude has not read yet, by id. A result that
    /// comes before Claude read one is not the turn's last: Claude goes on with them.
    unread: HashSet<String>,
    done: CancellationToken,
    /// The context at the turn's last model call (`context_of`).
    context: Option<u64>,
}

pub(crate) struct Actor {
    options: Arc<ClaudeOptions>,
    spec: SessionSpec,
    log: RawLog,
    session: SessionRef,
    /// The MCP config; removed on shutdown, before close returns.
    mcp_config: Option<McpFile>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    internal_rx: mpsc::UnboundedReceiver<Internal>,
    generations: HashMap<u64, Generation>,
    current: Option<u64>,
    next_generation: u64,
    schema: Option<Value>,
    respawn: bool,
    /// Claude has a transcript for the session id (after the first result, or when
    /// resuming); before that `--resume` fails, so a replacement reuses `--session-id`.
    started: bool,
    closed: bool,
    quota: Option<QuotaSignal>,
    pub(crate) turn: Option<TurnState>,
    next_turn: u64,
    control_seq: u64,
    controls: HashMap<String, Option<ControlResponse>>,
    life: CancellationToken,
}

/// The handle the engine holds.
pub struct ClaudeSession {
    session: SessionRef,
    tx: mpsc::Sender<Cmd>,
}

impl std::fmt::Debug for ClaudeSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeSession")
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

impl ClaudeSession {
    pub(crate) async fn begin(
        options: Arc<ClaudeOptions>,
        spec: SessionSpec,
        id: String,
        resume: bool,
    ) -> Result<Self, Error> {
        let log = match &spec.log_path {
            Some(path) => RawLog::open(path)?,
            None => RawLog::discard(),
        };
        let mut actor = Actor::new(
            options,
            spec,
            log,
            SessionRef {
                runtime: NAME.to_owned(),
                id,
            },
            resume,
        );
        if let Some(server) = actor.spec.ask_user.clone() {
            let path = mcp_dir(NAME, &actor.spec)?.join(format!("mcp-{}.json", actor.session.id));
            actor.mcp_config = Some(McpFile::write(NAME, path, &mcp_config_json(&server))?);
        }
        if let Err(e) = actor.spawn(None, false).await {
            // Reaped before the caller marks the session closed (#704).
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
            return Ok(()); // the actor is already gone
        }
        result.await.unwrap_or(Ok(()))
    }
}

fn start_error(message: String) -> Error {
    Error::Start {
        runtime: NAME,
        message,
    }
}

impl Actor {
    pub(crate) fn new(
        options: Arc<ClaudeOptions>,
        spec: SessionSpec,
        log: RawLog,
        session: SessionRef,
        started: bool,
    ) -> Self {
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        Self {
            options,
            spec,
            log,
            session,
            mcp_config: None,
            internal_tx,
            internal_rx,
            generations: HashMap::new(),
            current: None,
            next_generation: 0,
            schema: None,
            respawn: false,
            started,
            closed: false,
            quota: None,
            turn: None,
            next_turn: 0,
            control_seq: 0,
            controls: HashMap::new(),
            life: CancellationToken::new(),
        }
    }

    async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>) {
        loop {
            tokio::select! {
                biased;
                cmd = cmds.recv() => match cmd {
                    Some(Cmd::Turn { input, cancel, reply }) => {
                        let result = self.start_turn(input, cancel).await;
                        drop(reply.send(result));
                    }
                    Some(Cmd::Add { text, reply }) => {
                        let _caller_gone = reply.send(self.add(&text));
                    }
                    Some(Cmd::Interrupt { reply }) => {
                        let result = self.interrupt_current(FailureKind::Interrupted, self.options.interrupt_wait).await;
                        drop(reply.send(result));
                    }
                    Some(Cmd::Close { reply }) => {
                        let result = self.shutdown().await;
                        drop(reply.send(result));
                        return;
                    }
                    None => {
                        // The handle was dropped without close: stop everything.
                        drop(self.shutdown().await);
                        return;
                    }
                },
                Some(msg) = self.internal_rx.recv() => {
                    if let Some(turn) = self.handle(msg)
                        && self.turn.as_ref().is_some_and(|t| t.id == turn)
                    {
                        drop(self.interrupt_current(FailureKind::Timeout, self.options.interrupt_wait).await);
                    }
                }
            }
        }
    }

    /// Handles one internal message without waiting. Returns a turn whose deadline
    /// passed, for the caller to interrupt.
    pub(crate) fn handle(&mut self, msg: Internal) -> Option<u64> {
        match msg {
            Internal::Line { generation, line } => self.dispatch(generation, &line),
            Internal::Gone { generation } => self.gone(generation),
            Internal::Decided {
                generation,
                request_id,
                input,
                decision,
            } => {
                let alive = self.generations.get_mut(&generation).is_some_and(|g| {
                    drop(g.perms.remove(&request_id));
                    !g.done
                });
                if alive {
                    // ForSession is not forwarded: OpenChef never asks Claude to persist
                    // permission changes; the approver keeps its own session memory.
                    self.write(
                        generation,
                        &permission_response(&request_id, &input, &decision),
                    );
                }
            }
            Internal::TurnCancelled { turn } => {
                if let Some(t) = self.turn.as_mut().filter(|t| t.id == turn) {
                    t.stop.get_or_insert(FailureKind::Timeout);
                    return Some(turn);
                }
            }
        }
        None
    }

    /// Waits until `done` holds or `deadline` passes, handling messages meanwhile.
    async fn wait_until(&mut self, deadline: Instant, done: impl Fn(&Self) -> bool) -> bool {
        loop {
            if done(self) {
                return true;
            }
            tokio::select! {
                msg = self.internal_rx.recv() => match msg {
                    Some(msg) => drop(self.handle(msg)),
                    None => return done(self),
                },
                () = tokio::time::sleep_until(deadline) => return done(self),
            }
        }
    }

    // --- test support ----------------------------------------------------------------

    /// Adds a generation without a process (replay tests).
    #[cfg(test)]
    pub(crate) fn attach_detached(&mut self) -> u64 {
        let id = self.next_generation;
        self.next_generation += 1;
        drop(self.generations.insert(id, Generation::detached()));
        self.current = Some(id);
        id
    }

    /// Opens a turn on `generation` as if a user message was written (replay tests).
    #[cfg(test)]
    pub(crate) fn open_turn(&mut self, generation: u64) -> TurnEvents {
        let (tx, rx) = TurnSender::new();
        let ordinal = self.generations.get(&generation).map_or(0, |g| g.written);
        if let Some(g) = self.generations.get_mut(&generation) {
            g.written += 1;
        }
        self.next_turn += 1;
        self.turn = Some(TurnState {
            id: self.next_turn,
            generation,
            ordinal,
            tx,
            stop: None,
            tools: HashSet::new(),
            skip: HashSet::new(),
            unread: HashSet::new(),
            done: CancellationToken::new(),
            context: None,
        });
        rx
    }
}

/// Validates a spec before anything starts.
pub(crate) fn validate(spec: &SessionSpec) -> Result<(), Error> {
    let _mode = mode_and_tools(spec);
    if !spec.dir.is_dir() {
        return Err(start_error(format!(
            "working directory {} does not exist",
            spec.dir.display()
        )));
    }
    Ok(())
}
