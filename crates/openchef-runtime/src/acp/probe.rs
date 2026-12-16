//! What an ACP agent says about itself before any work (D-095): `initialize` gives its
//! name, version and what its prompts take in; `session/new` in an empty folder tells
//! whether it is signed in and which models it offers. No prompt is sent, so no quota
//! is spent; the process is closed at once.

use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use openchef_procs::{Process, Spec, Stderr};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::protocol::{SessionResult, find_option, offers_asking_mode};
use crate::linerpc::{self, Peer};
use crate::{Error, generic};

/// What an agent said in its handshake.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of one handshake"
)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Probe {
    /// The name it gave (`agentInfo.name`), when it gave one.
    pub name: Option<String>,
    /// The version it gave (`agentInfo.version`).
    pub version: Option<String>,
    /// Its prompts take audio (`promptCapabilities.audio`).
    pub audio: bool,
    /// Its prompts take images (`promptCapabilities.image`).
    pub image: bool,
    /// `session/new` worked: it is signed in, or needs no account.
    pub signed_in: bool,
    /// Why `session/new` failed, when it did (usually "authentication required").
    pub problem: Option<String>,
    /// The models its session offers (the `model` config option).
    pub models: Vec<String>,
    /// Its session offers a mode that asks before edits and commands (#538, D-102);
    /// without one it runs only confined.
    pub asks: bool,
}

#[derive(Default, Deserialize)]
struct Init {
    #[serde(default, rename = "agentInfo")]
    agent_info: Option<AgentInfo>,
    #[serde(default, rename = "agentCapabilities")]
    capabilities: Option<AgentCapabilities>,
}

#[derive(Default, Deserialize)]
struct AgentInfo {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Default, Deserialize)]
struct AgentCapabilities {
    #[serde(default, rename = "promptCapabilities")]
    prompt: Option<PromptCapabilities>,
}

#[derive(Default, Deserialize)]
struct PromptCapabilities {
    #[serde(default)]
    audio: bool,
    #[serde(default)]
    image: bool,
}

/// Starts `binary` with `args` in `dir` with exactly `env`, shakes hands and closes it.
/// Each call waits at most `wait`.
///
/// # Errors
///
/// The agent could not be started, or `initialize` failed: it does not speak ACP with
/// these arguments. A failed `session/new` is a result ([`Probe::problem`]).
pub async fn probe(
    binary: &Path,
    args: &[String],
    dir: &Path,
    env: Vec<(String, String)>,
    wait: Duration,
) -> Result<Probe, Error> {
    let name = generic::NAME;
    let launch = crate::program::start_launch(name, binary)?;
    let spec = Spec {
        program: launch.program,
        args: launch
            .script
            .into_iter()
            .map(Into::into)
            .chain(args.iter().map(Into::into))
            .collect(),
        dir: Some(dir.to_path_buf()),
        env: env.into_iter().map(|(k, v)| (k.into(), v.into())).collect(),
        stderr: Stderr::Piped,
    };
    let mut process = tokio::task::spawn_blocking(move || Process::start(spec))
        .await
        .map_err(|e| start(format!("start task: {e}")))??;
    let Some(stdout) = process.take_stdout() else {
        drop(process.close().await);
        return Err(start("no stdout"));
    };
    // What the agent printed besides JSON-RPC, kept for a failed handshake (#535):
    // VS Code's Copilot stub says on stdout what to install and exits.
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let read = read_stderr(process.take_stderr(), Arc::clone(&said));
    let heard = Arc::clone(&said);
    let (peer, _notifications) = Peer::new(
        stdout,
        Arc::new(process.stdin()),
        linerpc::Options {
            log: None,
            handler: None,
            max_line: None,
            on_protocol_error: Some(Arc::new(move |line: &[u8], _: &str| {
                keep(&heard, &String::from_utf8_lossy(line));
            })),
        },
    );
    let result = shake(&peer, dir, wait).await;
    if result.is_err() {
        // A program that printed its reason and left breaks the pipe before its words are
        // read: let stdout end first. One that stays open must not hold the probe up.
        drop(
            tokio::time::timeout(Duration::from_millis(500), peer.closed().cancelled_owned()).await,
        );
    }
    // The probe's process is done either way; a close error changes nothing it said.
    drop(process.close().await);
    let Err(mut e) = result else { return result };
    // A child that keeps stderr open must not hold the probe up.
    drop(tokio::time::timeout(Duration::from_millis(500), read.cancelled()).await);
    let words = said
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .join(" / ");
    if let Error::Start { message, .. } = &mut e
        && !words.is_empty()
    {
        *message = format!("{message} (output: {words})");
    }
    Err(e)
}

/// The agent's last lines kept for a failed handshake.
const KEPT_LINES: usize = 3;
/// The longest line kept, in characters.
const KEPT_CHARS: usize = 300;

/// Keeps `line`, trimmed and cut, among the last [`KEPT_LINES`].
fn keep(said: &Mutex<Vec<String>>, line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
    said.push(line.chars().take(KEPT_CHARS).collect());
    if said.len() > KEPT_LINES {
        drop(said.remove(0));
    }
}

/// Reads `pipe` into `said` on a thread; the token is cancelled when it ends.
fn read_stderr(
    pipe: Option<std::process::ChildStderr>,
    said: Arc<Mutex<Vec<String>>>,
) -> CancellationToken {
    let done = CancellationToken::new();
    let Some(pipe) = pipe else {
        done.cancel();
        return done;
    };
    let finished = done.clone();
    let spawned = std::thread::Builder::new()
        .name("openchef-acp-probe-stderr".to_owned())
        .spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                keep(&said, &line);
            }
            finished.cancel();
        });
    if spawned.is_err() {
        // Without the reader the probe still answers; it only says less.
        done.cancel();
    }
    done
}

async fn shake(peer: &Peer, dir: &Path, wait: Duration) -> Result<Probe, Error> {
    let init = json!({
        "protocolVersion": 1,
        "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
        "clientInfo": { "name": "openchef", "title": "OpenChef", "version": env!("CARGO_PKG_VERSION") },
    });
    let init: Init = serde_json::from_value(call(peer, "initialize", init, wait).await?)
        .map_err(|e| start(format!("initialize: {e}")))?;
    let prompt = init.capabilities.and_then(|c| c.prompt).unwrap_or_default();
    let info = init.agent_info.unwrap_or_default();
    let mut probe = Probe {
        name: info.name,
        version: info.version,
        audio: prompt.audio,
        image: prompt.image,
        ..Probe::default()
    };
    let new = json!({ "cwd": dir.to_string_lossy(), "mcpServers": [] });
    match session_new(peer, new, wait).await {
        Ok(v) => {
            let session: SessionResult = serde_json::from_value(v).unwrap_or_default();
            probe.signed_in = !session.session_id.is_empty();
            probe.asks = offers_asking_mode(&session.config_options);
            probe.models = find_option(&session.config_options, "model")
                .map_or_else(Vec::new, |o| {
                    o.options.iter().map(|m| m.value.clone()).collect()
                });
        }
        // The agent's own words: "Authentication required: Use /auth to sign in …".
        Err(Rpc(message)) => probe.problem = Some(message),
    }
    Ok(probe)
}

/// Why `session/new` failed, in the agent's words.
struct Rpc(String);

async fn session_new(peer: &Peer, params: Value, wait: Duration) -> Result<Value, Rpc> {
    let none = CancellationToken::new();
    match tokio::time::timeout(wait, peer.call::<Value>("session/new", params, &none)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(crate::linerpc::Error::Rpc { error, .. })) => Err(Rpc(error.message)),
        Ok(Err(e)) => Err(Rpc(e.to_string())),
        Err(_) => Err(Rpc(format!("no answer to session/new within {wait:?}"))),
    }
}

async fn call(peer: &Peer, method: &str, params: Value, wait: Duration) -> Result<Value, Error> {
    let none = CancellationToken::new();
    match tokio::time::timeout(wait, peer.call::<Value>(method, params, &none)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(start(format!("{method}: {e}"))),
        Err(_) => Err(start(format!("{method}: no response within {wait:?}"))),
    }
}

fn start(message: impl Into<String>) -> Error {
    Error::Start {
        runtime: generic::NAME,
        message: message.into(),
    }
}
