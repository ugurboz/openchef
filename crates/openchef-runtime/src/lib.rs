//! The contract between the engine and the agent CLIs it drives (`docs/architecture.md`
//! §6). Adapters implement [`Runtime`] and [`Session`]; the engine only sees the
//! normalized types here. Shared plumbing: [`rawlog`] (every protocol line, raw first),
//! [`linerpc`] (JSON-RPC over newline-delimited JSON) and [`TurnSender`] (a turn's event
//! stream that never blocks its producer).

/// How many orders (turn, interrupt, close) may wait for a session's actor (D-030:
/// bounded). One caller drives a session, so a handful is plenty; a full queue makes
/// the caller wait, never grows memory.
pub(crate) const SESSION_COMMANDS: usize = 8;

pub mod acp;
pub mod agy;
mod approval;
pub mod claude;
pub mod codex;
pub mod cursor;
mod error;
mod event;
pub mod generic;
pub mod linerpc;
mod mcpfile;
pub mod opencode;
mod program;
pub mod rawlog;
pub mod schema;
mod spec;
mod turn;
mod winshell;

pub use approval::{
    ApprovalRequest, Approver, ApproverError, BoxFuture, Decision, Question, RequestKind,
};
pub use error::Error;
pub use event::{
    Event, EventBody, Failure, FailureKind, QuotaSignal, QuotaWindow, ToolCall, ToolResult,
    TurnResult, Usage,
};
pub use program::{Launch, ProgramProblem, resolve_launch, resolve_program};
pub use spec::{
    INVARIANT_DENY_RULES, McpServer, OnSpawn, OwnSetup, Runtime, Session, SessionRef, SessionSpec,
    ToolHook, TurnEvents, TurnInput, nearest_effort, parse_mode,
};
pub use turn::TurnSender;
pub use winshell::WindowsShell;
