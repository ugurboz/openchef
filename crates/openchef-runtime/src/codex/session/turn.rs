//! Turn bookkeeping and cancellation: starting a turn, adopting Codex's turn id,
//! interrupting and ending it, and shutting the session down.

use std::time::Instant;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{
    Actor, CLOSE_GRACE, CLOSE_TIMEOUT, ENDED_KEPT, Internal, SETTLE, Starting, TurnState, call,
    protocol_error, start_error,
};
use crate::codex::protocol::{Terminals, TokenBreakdown, TurnStartResponse};
use crate::linerpc::Peer;
use crate::rawlog::{Dir, RawLog};
use crate::{
    Error, EventBody, Failure, FailureKind, TurnEvents, TurnInput, TurnSender, nearest_effort,
};

/// Interrupts turn `t` and ends the commands it started: Codex ends only the turn and lets
/// them run on (seen live with 0.172).
fn stop_turn(
    peer: Peer,
    log: RawLog,
    thread: String,
    t: &TurnState,
) -> impl Future<Output = Result<(), Error>> + use<> {
    let turn = t.codex_id.clone().unwrap_or_default();
    let kept = t.kept.clone();
    async move {
        let none = CancellationToken::new();
        let params = json!({ "threadId": thread, "turnId": turn });
        let interrupted = call::<Value>(&peer, "turn/interrupt", params, &none).await;
        let params = json!({ "threadId": thread });
        let running: Terminals =
            match call(&peer, "thread/backgroundTerminals/list", params, &none).await {
                Ok(running) => running,
                Err(e) => {
                    log.note(Dir::Note, &format!("codex: running commands unknown: {e}"));
                    Terminals::default()
                }
            };
        for c in running.data {
            if kept.contains(&c.item_id) {
                continue;
            }
            let params = json!({ "threadId": thread, "processId": c.process_id });
            let end = "thread/backgroundTerminals/terminate";
            if let Err(e) = call::<Value>(&peer, end, params, &none).await {
                log.note(Dir::Note, &format!("codex: a command goes on: {e}"));
            }
        }
        interrupted.map(drop)
    }
}

impl Actor {
    pub(super) fn start_turn(
        &mut self,
        input: &TurnInput,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<TurnEvents, Error>>,
    ) {
        if self.closed {
            drop(reply.send(Err(Error::SessionClosed)));
            return;
        }
        if self.turn.is_some() {
            drop(reply.send(Err(Error::TurnInProgress)));
            return;
        }
        self.next_turn += 1;
        let id = self.next_turn;
        let (tx, rx) = TurnSender::new();
        self.turn = Some(TurnState {
            id,
            codex_id: None,
            tx,
            started: Instant::now(),
            want_schema: input.output_schema.is_some(),
            final_text: String::new(),
            usage_base: None,
            usage_last: TokenBreakdown::default(),
            context: None,
            denials: 0,
            last_error: None,
            stop: None,
            early: Vec::new(),
            kept: self.commands.clone(),
            done: CancellationToken::new(),
            perms: self.peer.closed().child_token(),
        });
        let mut params = json!({
            "threadId": self.session.id,
            "input": [{ "type": "text", "text": input.text }],
        });
        if let Some(effort) = nearest_effort(self.spec.effort, &self.efforts) {
            params["effort"] = json!(effort.as_str());
        }
        if let Some(schema) = &input.output_schema {
            params["outputSchema"] = schema.clone();
        }
        self.starting = Some(Starting {
            turn: id,
            rx,
            cancel,
            reply,
        });
        let (peer, internal) = (self.peer.clone(), self.internal_tx.clone());
        // Not the turn's deadline: once the request is out Codex starts the turn, and
        // only its id lets OpenChef interrupt it. A deadline that fires meanwhile is
        // acted on in `started` (#206). The call still ends on CALL_TIMEOUT or close.
        let no_deadline = CancellationToken::new();
        drop(tokio::spawn(async move {
            let result = call::<TurnStartResponse>(&peer, "turn/start", params, &no_deadline)
                .await
                .and_then(|r| {
                    if r.turn.id.is_empty() {
                        Err(protocol_error("turn/start returned no turn id"))
                    } else {
                        Ok(r.turn.id)
                    }
                });
            drop(internal.send(Internal::Started { turn: id, result }));
        }));
    }

    pub(super) fn started(&mut self, turn: u64, result: Result<String, Error>) {
        let Some(starting) = self.starting.take_if(|s| s.turn == turn) else {
            return;
        };
        match result {
            Ok(codex_id) => {
                self.adopt_turn_id(turn, &codex_id);
                if let Some(t) = self.turn.as_ref().filter(|t| t.id == turn) {
                    let (cancel, done, internal) = (
                        starting.cancel.clone(),
                        t.done.clone(),
                        self.internal_tx.clone(),
                    );
                    let closed = self.peer.closed();
                    // A deadline that fired during turn/start is already cancelled here,
                    // so the started turn is interrupted by its id and ends as a timeout.
                    drop(tokio::spawn(async move {
                        tokio::select! {
                            () = cancel.cancelled() => drop(internal.send(Internal::Cancelled { turn })),
                            () = done.cancelled() => {}
                            () = closed.cancelled() => {}
                        }
                    }));
                }
                drop(starting.reply.send(Ok(starting.rx)));
            }
            Err(e) => {
                if let Some(mut t) = self.turn.take_if(|t| t.id == turn) {
                    t.done.cancel();
                    let _ended = t.tx.finish(EventBody::TurnFailed(Failure::new(
                        FailureKind::Protocol,
                        e.to_string(),
                    )));
                }
                drop(starting.reply.send(Err(e)));
            }
        }
    }

    /// Records the turn id (first source wins: the turn/start response or turn/started)
    /// and replays notifications held back while it was unknown.
    pub(super) fn adopt_turn_id(&mut self, turn: u64, codex_id: &str) {
        let Some(t) = self
            .turn
            .as_mut()
            .filter(|t| t.id == turn && t.codex_id.is_none())
        else {
            return;
        };
        t.codex_id = Some(codex_id.to_owned());
        let early = std::mem::take(&mut t.early);
        for n in &early {
            self.on_notification(n);
        }
    }

    /// The caller's deadline: mark the turn, interrupt Codex, then end the turn once the
    /// interrupt is answered (or failed), so the next turn does not overlap it.
    pub(super) fn cancelled(&mut self, turn: u64) {
        let Some(t) = self.turn.as_mut().filter(|t| t.id == turn) else {
            return;
        };
        t.stop = Some(FailureKind::Timeout); // before interrupting: Codex may confirm at once
        t.perms.cancel();
        let stop = stop_turn(
            self.peer.clone(),
            self.log.clone(),
            self.session.id.clone(),
            t,
        );
        let (internal, log, done) = (self.internal_tx.clone(), self.log.clone(), t.done.clone());
        drop(tokio::spawn(async move {
            if let Err(e) = stop.await {
                log.note(
                    Dir::Note,
                    &format!("codex: interrupt after the deadline failed: {e}"),
                );
            } else {
                // Codex ends the turn after it answers; a turn still open then is
                // abandoned with its process (`CancelSettled`).
                tokio::select! {
                    () = done.cancelled() => {}
                    () = tokio::time::sleep(SETTLE) => {}
                }
            }
            drop(internal.send(Internal::CancelSettled { turn }));
        }));
    }

    /// Adds a message to the running turn (`turn/steer`). Codex refuses it once the turn
    /// is over, so what it takes is read in this turn.
    pub(super) fn add(&self, text: &str, reply: oneshot::Sender<bool>) {
        let running = self.turn.as_ref().filter(|t| t.stop.is_none());
        let Some(id) = running.and_then(|t| t.codex_id.clone()) else {
            let _caller_gone = reply.send(false);
            return;
        };
        let params = json!({
            "threadId": self.session.id,
            "expectedTurnId": id,
            "input": [{ "type": "text", "text": text }],
        });
        let (peer, log) = (self.peer.clone(), self.log.clone());
        drop(tokio::spawn(async move {
            let taken = call::<Value>(&peer, "turn/steer", params, &CancellationToken::new()).await;
            if let Err(e) = &taken {
                log.note(Dir::Note, &format!("codex: turn/steer refused: {e}"));
            }
            let _caller_gone = reply.send(taken.is_ok());
        }));
    }

    pub(super) fn interrupt(&mut self, reply: oneshot::Sender<Result<(), Error>>) {
        let Some(t) = self.turn.as_mut() else {
            drop(reply.send(Ok(())));
            return;
        };
        // Marked first: a message added now is not steered into a stopped turn (#704).
        t.stop.get_or_insert(FailureKind::Interrupted);
        t.perms.cancel();
        let stop = stop_turn(
            self.peer.clone(),
            self.log.clone(),
            self.session.id.clone(),
            t,
        );
        drop(tokio::spawn(async move { drop(reply.send(stop.await)) }));
    }

    /// Clears the turn before sending its terminal event, so a consumer that starts the
    /// next turn as soon as the stream ends never sees `TurnInProgress`.
    pub(crate) fn end_turn(&mut self, body: EventBody) {
        // File-change paths serve the turn's approval requests only.
        self.items.clear();
        if let Some(mut t) = self.turn.take() {
            t.done.cancel();
            t.perms.cancel();
            if let Some(id) = t.codex_id.take() {
                if self.ended.len() == ENDED_KEPT {
                    drop(self.ended.pop_front());
                }
                self.ended.push_back(id);
            }
            let _ended = t.tx.finish(body);
        }
    }

    /// Codex did not end a turn it was told to stop: it may still work on it, so the
    /// session ends and its process goes; the next turn resumes in a new one (#704).
    pub(super) fn abandon(&mut self) {
        self.closed = true;
        if let Some(process) = self.process.take() {
            drop(tokio::spawn(async move {
                drop(
                    process
                        .terminate(CLOSE_GRACE, &CancellationToken::new())
                        .await,
                );
            }));
        }
    }

    /// The app server is gone.
    pub(super) fn gone(&mut self) {
        self.closed = true;
        let ended = self.turn.as_ref().map(|t| t.id);
        if let Some(t) = &self.turn {
            let mut message = "codex app-server exited during the turn".to_owned();
            if let Some(e) = self.peer.stop_error() {
                message = format!("{message}: {e}");
            }
            let mut f = Failure::new(FailureKind::Crashed, message);
            f.usage = t.usage();
            self.end_turn(EventBody::TurnFailed(f));
        }
        // The server can exit right after answering turn/start, before that answer
        // reaches the actor. The turn was sent, so it ends as crashed, like any turn
        // the server dies in; only a turn that never started is refused.
        if let Some(s) = self.starting.take() {
            let reply = if ended == Some(s.turn) {
                Ok(s.rx)
            } else {
                Err(Error::SessionClosed)
            };
            drop(s.reply.send(reply));
        }
    }

    pub(super) async fn shutdown(&mut self) -> Result<(), Error> {
        self.closed = true;
        if let Some(t) = &self.turn {
            let mut f = Failure::new(FailureKind::Interrupted, "session closed");
            f.usage = t.usage();
            self.end_turn(EventBody::TurnFailed(f));
        }
        if let Some(s) = self.starting.take() {
            drop(s.reply.send(Err(Error::SessionClosed)));
        }
        let mut result = Ok(());
        if let Some(process) = self.process.take() {
            // `terminate` escalates to SIGKILL and waits for the reap itself; a timeout
            // around it stopped short of the kill (#704).
            if let Err(e) = process
                .terminate(CLOSE_GRACE, &CancellationToken::new())
                .await
            {
                result = Err(e.into());
            }
        }
        let closed = self.peer.closed();
        // The reader ends with the process; a stuck pipe must not wedge close.
        let _reader_done = tokio::time::timeout(CLOSE_TIMEOUT, closed.cancelled()).await;
        if let Some(e) = self.log.error() {
            result = result.and(Err(start_error(format!("raw log: {e}"))));
        }
        result
    }
}
