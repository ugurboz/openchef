//! The app-server process: its stderr, the requests it sends OpenChef, and the
//! handshake that opens or resumes the thread.

use std::io::{BufRead as _, BufReader};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    Actor, Internal, Thread, call, call_error, protocol_error, start_error, thread_params,
};
use crate::Error;
use crate::codex::protocol::{ModelList, RateLimits, ThreadResponse};
use crate::linerpc::{Handler, Peer, RpcError};
use crate::rawlog::{Dir, RawLog};

/// Copies the CLI's stderr into the raw log. The receiver gets the first line that
/// says Codex could not open one of its databases ([`cannot_open_database`]).
pub(super) fn copy_stderr(
    pipe: Option<std::process::ChildStderr>,
    log: &RawLog,
) -> oneshot::Receiver<String> {
    let (found, database_error) = oneshot::channel();
    let Some(pipe) = pipe else {
        return database_error;
    };
    let writer = log.clone();
    let spawned = thread::Builder::new()
        .name("openchef-codex-stderr".to_owned())
        .spawn(move || {
            let mut found = Some(found);
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                writer.note(Dir::Stderr, &line);
                if cannot_open_database(&line)
                    && let Some(tx) = found.take()
                {
                    // A session that started fine dropped the receiver; nothing waits.
                    drop(tx.send(line));
                }
            }
        });
    if let Err(e) = spawned {
        // Without the thread the CLI's stderr is lost, not the session.
        log.note(Dir::Note, &format!("codex: cannot read stderr: {e}"));
    }
    database_error
}

/// Whether `line` is Codex saying it could not open one of the SQLite databases it
/// opens at start, as `codex app-server` 0.174 prints it before it exits (#290).
pub(super) fn cannot_open_database(line: &str) -> bool {
    line.contains("failed to initialize sqlite state runtime")
        && line.contains("unable to open database file")
}

/// How long a confined session that failed to start waits for the end of stderr. The
/// process is gone by then; the bound covers a pipe something else keeps open.
pub(super) const STDERR_WAIT: Duration = Duration::from_secs(2);

/// `e`, or, when Codex said it could not open a database, its words and what to do.
/// In the sandbox the top of the state home is read-only, so a database Codex has not
/// made before cannot be created there (#290).
pub(super) async fn with_database_hint(
    e: Error,
    database_error: oneshot::Receiver<String>,
) -> Error {
    match tokio::time::timeout(STDERR_WAIT, database_error).await {
        Ok(Ok(line)) => start_error(format!(
            "Codex cannot create a database it needs inside the sandbox ({line}); {}",
            crate::codex::OUTSIDE_SANDBOX_HINT
        )),
        Ok(Err(_)) | Err(_) => e,
    }
}

/// Forwards server requests to the actor. It first waits until the actor has taken
/// every notification read before the request, so state they carry (file-change
/// paths) is known when the request is handled.
pub(super) fn request_handler(
    tx: mpsc::UnboundedSender<Internal>,
    peer: Arc<OnceLock<Peer>>,
) -> Handler {
    Arc::new(move |method, params, cancel| {
        let tx = tx.clone();
        let peer = peer.get().cloned();
        Box::pin(async move {
            if let Some(peer) = peer {
                // An error means the peer closed; the request then fails below.
                let _ordered = peer.barrier(&cancel).await;
            }
            let (reply, result) = oneshot::channel();
            tx.send(Internal::Request {
                method,
                params,
                cancel,
                reply,
            })
            .map_err(|_| RpcError::server("OpenChef session is closed"))?;
            result
                .await
                .unwrap_or_else(|_| Err(RpcError::server("OpenChef session is closed")))
        })
    })
}

impl Actor {
    pub(super) async fn handshake(
        &mut self,
        client_version: &str,
        thread: Thread,
    ) -> Result<(), Error> {
        let none = CancellationToken::new();
        let info = json!({
            "clientInfo": { "name": "openchef", "title": "OpenChef", "version": client_version },
            // For `thread/backgroundTerminals/*`, which end the commands of a stopped turn.
            "capabilities": { "experimentalApi": true },
        });
        call::<Value>(&self.peer, "initialize", info, &none).await?;
        self.peer
            .notify("initialized", Value::Null)
            .await
            .map_err(call_error)?;
        let models: ModelList = call(&self.peer, "model/list", json!({}), &none).await?;
        self.efforts = models.supported_efforts(self.spec.model.as_deref());
        match call::<RateLimits>(&self.peer, "account/rateLimits/read", Value::Null, &none).await {
            Ok(r) => self.limits = r.rate_limits,
            // Rate limits are informative; an account without them must not block work.
            Err(e) => self.log.note(
                Dir::Note,
                &format!("codex: account/rateLimits/read failed: {e}"),
            ),
        }
        let id = match thread {
            Thread::New => {
                let res: ThreadResponse = call(
                    &self.peer,
                    "thread/start",
                    thread_params(&self.spec, &[]),
                    &none,
                )
                .await?;
                if res.thread.id.is_empty() {
                    return Err(protocol_error("thread/start returned no thread id"));
                }
                res.thread.id
            }
            Thread::Resume(id) => {
                let extra = [("threadId", json!(id)), ("excludeTurns", json!(true))];
                let _res: ThreadResponse = call(
                    &self.peer,
                    "thread/resume",
                    thread_params(&self.spec, &extra),
                    &none,
                )
                .await?;
                id
            }
        };
        self.session.id = id;
        Ok(())
    }
}
