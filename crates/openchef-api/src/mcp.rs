//! OpenChef's stdio MCP servers (D-024), ported from Go `internal/mcp`. An agent's
//! server offers exactly one tool, `ask_user`, through which agents put questions to
//! the user (§9.2; M1 findings: every tool a server lists is offered to the model, so
//! nothing else is exposed); answers come from the daemon's approval queue. Chef's
//! server offers Chef's tools (D-046), which the daemon checks before it acts.

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, PoisonError};

use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::{self, CODE_METHOD_NOT_FOUND, Handler, LineSink, Peer, RpcError};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{CODE_INVALID_PARAMS, Error};

/// The server's name: Claude sees the tool as `mcp__openchef__ask_user`.
pub const SERVER_NAME: &str = "openchef";
/// The one tool.
pub const TOOL_NAME: &str = "ask_user";

/// The tool's result when nobody answers.
pub const UNANSWERED: &str = "No one is available to answer right now. Make the most \
    reasonable choice, say which one you made in your final answer, and continue.";

/// The longest question accepted, in characters.
pub const MAX_QUESTION: usize = 4000;

/// The MCP revisions this server speaks, newest first.
const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// Puts a question to the user. `Ok(None)` means nobody answered; `Err` that the user
/// could not be reached. Must stop when `cancel` fires.
pub trait Asker: Send + Sync + 'static {
    /// Asks and waits for the answer.
    fn ask(
        &self,
        question: String,
        options: Vec<String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<Option<String>, String>>;
}

/// The tools one server offers.
pub trait Tools: Send + Sync + 'static {
    /// Their specs, for `tools/list`.
    fn list(&self) -> Vec<Value>;
    /// Runs one: the text for the model and whether it is an error. An unknown tool is
    /// an invalid-params error. Must stop when `cancel` fires.
    fn call(
        &self,
        name: String,
        args: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<(String, bool), RpcError>>;
}

/// Runs an agent's `ask_user` server on `reader`/`writer` until the input ends. A
/// question in flight when the agent goes away is cancelled, which withdraws it from
/// the queue.
///
/// # Errors
///
/// [`Error::Mcp`] when the input could not be read.
pub async fn serve(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
    asker: Arc<dyn Asker>,
    version: &str,
) -> Result<(), Error> {
    serve_tools(reader, writer, Arc::new(AskUser(asker)), version).await
}

/// Runs a server offering `tools` on `reader`/`writer` until the input ends.
///
/// # Errors
///
/// [`Error::Mcp`] when the input could not be read.
pub async fn serve_tools(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
    tools: Arc<dyn Tools>,
    version: &str,
) -> Result<(), Error> {
    let version = version.to_owned();
    let handler: Handler = Arc::new(move |method, params, cancel| {
        handle(&method, params, cancel, tools.as_ref(), &version)
    });
    let sink = Arc::new(WriterSink(Mutex::new(Box::new(writer))));
    let (peer, mut notifications) = Peer::new(
        reader,
        sink,
        linerpc::Options {
            handler: Some(handler),
            ..linerpc::Options::default()
        },
    );
    // `initialized` and `cancelled` need nothing: a cancelled call ends with the input.
    while notifications.recv().await.is_some() {}
    peer.closed().cancelled().await;
    match peer.stop_error() {
        None => Ok(()),
        Some(e) => Err(Error::Mcp(e)),
    }
}

/// Writes each line to the writer, in order. The lock guards one small write and is
/// never held across `.await` (D-030).
struct WriterSink(Mutex<Box<dyn Write + Send>>);

impl LineSink for WriterSink {
    fn send_line(&self, mut line: Vec<u8>) -> BoxFuture<'static, io::Result<()>> {
        line.push(b'\n');
        let written = {
            let mut w = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            w.write_all(&line).and_then(|()| w.flush())
        };
        Box::pin(async move { written })
    }
}

fn handle(
    method: &str,
    params: Value,
    cancel: CancellationToken,
    tools: &dyn Tools,
    version: &str,
) -> BoxFuture<'static, Result<Value, RpcError>> {
    let ready = |v: Result<Value, RpcError>| -> BoxFuture<'static, Result<Value, RpcError>> {
        Box::pin(async move { v })
    };
    match method {
        "initialize" => ready(Ok(initialize(&params, version))),
        "ping" => ready(Ok(json!({}))),
        "tools/list" => ready(Ok(json!({ "tools": tools.list() }))),
        "tools/call" => match serde_json::from_value::<CallParams>(params) {
            Ok(p) => {
                let call = tools.call(p.name, p.arguments, cancel);
                Box::pin(async move {
                    let (text, is_error) = call.await?;
                    Ok(tool_result(&text, is_error))
                })
            }
            Err(e) => ready(Err(invalid(format!("invalid params: {e}")))),
        },
        other => ready(Err(RpcError {
            code: CODE_METHOD_NOT_FOUND,
            message: format!("method not found: {other}"),
            data: None,
        })),
    }
}

/// The handshake: the client's protocol revision when we speak it, else our newest.
fn initialize(params: &Value, version: &str) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let v = PROTOCOL_VERSIONS
        .iter()
        .find(|v| Some(**v) == asked)
        .unwrap_or(&PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": v,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": version },
    })
}

fn tool_spec() -> Value {
    json!({
        "name": TOOL_NAME,
        "description": "Ask the user a question when you cannot proceed without their decision. \
            Use it sparingly: only for choices that change the result. The call waits until \
            they answer.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "question": { "type": "string", "description": "The question, self-contained." },
                "options": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Suggested answers, if the choice is between a few.",
                },
            },
            "required": ["question"],
            "additionalProperties": false,
        },
    })
}

#[derive(Deserialize)]
struct CallParams {
    name: String,
    #[serde(default)]
    arguments: Value,
}

fn invalid(message: String) -> RpcError {
    RpcError {
        code: CODE_INVALID_PARAMS,
        message,
        data: None,
    }
}

/// An agent's one tool, `ask_user`.
struct AskUser(Arc<dyn Asker>);

#[derive(Default, Deserialize)]
struct AskArguments {
    #[serde(default)]
    question: String,
    #[serde(default)]
    options: Vec<String>,
}

impl Tools for AskUser {
    fn list(&self) -> Vec<Value> {
        vec![tool_spec()]
    }

    fn call(
        &self,
        name: String,
        args: Value,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<(String, bool), RpcError>> {
        if name != TOOL_NAME {
            return Box::pin(async move { Err(invalid(format!("unknown tool: {name}"))) });
        }
        let a: AskArguments = if args.is_null() {
            AskArguments::default()
        } else {
            match serde_json::from_value(args) {
                Ok(a) => a,
                Err(e) => {
                    return Box::pin(async move { Err(invalid(format!("invalid params: {e}"))) });
                }
            }
        };
        let question = a.question.trim().to_owned();
        if question.is_empty() || question.chars().count() > MAX_QUESTION {
            let refused =
                format!("{TOOL_NAME} needs a question of 1 to {MAX_QUESTION} characters.");
            return Box::pin(async move { Ok((refused, true)) });
        }
        let asker = Arc::clone(&self.0);
        Box::pin(async move {
            let answered = asker.ask(question, a.options, cancel.clone()).await;
            if cancel.is_cancelled() {
                return Err(RpcError::server("cancelled"));
            }
            Ok(match answered {
                Ok(Some(answer)) if !answer.is_empty() => (answer, false),
                Ok(_) => (UNANSWERED.to_owned(), false),
                // The agent gets a usable answer; failing the tool call helps no one.
                Err(e) => (
                    format!("OpenChef could not reach the user ({e}). {UNANSWERED}"),
                    false,
                ),
            })
        })
    }
}

fn tool_result(text: &str, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error,
    })
}
