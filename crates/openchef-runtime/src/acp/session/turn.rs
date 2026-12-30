//! Turn bookkeeping and cancellation: starting a turn, sending its prompt, the prompt's
//! result, interrupting and ending the turn, and shutting the session down.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use openchef_procs::Process;
use serde_json::json;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{
    Actor, BARRIER_TIMEOUT, EXIT_WAIT, Internal, MAX_REPAIRS, MAX_RESUMES_AFTER_REFUSAL, Prompted,
    TurnState, after_refusal, lock, validate,
};
use crate::acp::protocol::{PromptResult, add_usage, classify_error, stop_failure};
use crate::acp::start_error;
use crate::linerpc::{self};
use crate::rawlog::Dir;
use crate::schema::{self, Schema};
use crate::{
    Error, EventBody, Failure, FailureKind, TurnEvents, TurnInput, TurnResult, TurnSender, Usage,
};

impl Actor {
    pub(super) async fn start_turn(
        &mut self,
        input: &TurnInput,
        cancel: CancellationToken,
    ) -> Result<TurnEvents, Error> {
        let schema = input
            .output_schema
            .as_ref()
            .map(Schema::compile)
            .transpose()?;
        if self.closed {
            return Err(Error::SessionClosed);
        }
        if self.turn.is_some() {
            return Err(Error::TurnInProgress);
        }
        let current = self.current.and_then(|g| self.generations.get(&g));
        if self.respawn || current.is_none_or(|g| g.routed || g.peer.closed().is_cancelled()) {
            if let Some(old) = self.current {
                self.kill(old);
            }
            self.start().await?;
        }
        let Some(generation) = self.current else {
            return Err(Error::SessionClosed);
        };
        let mut text = input.text.clone();
        if let Some(raw) = &input.output_schema {
            text.push_str(&schema::instruction(raw));
        }
        let rx = self.open_turn(generation, schema);
        let Some(t) = &self.turn else {
            return Err(Error::SessionClosed);
        };
        let (id, done) = (t.id, t.done.clone());
        self.send_prompt(id, generation, &text);
        let internal = self.internal_tx.clone();
        drop(tokio::spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => drop(internal.send(Internal::TurnCancelled { turn: id })),
                () = done.cancelled() => {}
            }
        }));
        Ok(rx)
    }

    pub(crate) fn open_turn(&mut self, generation: u64, schema: Option<Schema>) -> TurnEvents {
        self.next_turn += 1;
        let (tx, rx) = TurnSender::new();
        self.turn = Some(TurnState {
            id: self.next_turn,
            generation,
            tx,
            started: Instant::now(),
            stop: None,
            text: String::new(),
            tools: HashSet::new(),
            results: HashSet::new(),
            calls: HashMap::new(),
            refused_calls: HashMap::new(),
            denials: 0,
            refused: None,
            resumed_after_refusal: 0,
            cost_base: self.cost,
            usage: Usage::default(),
            schema,
            repairs: 0,
            interrupting: false,
            perms: self.life.child_token(),
            done: CancellationToken::new(),
            waiters: Vec::new(),
        });
        rx
    }

    /// Sends one `session/prompt` and reports once every update that preceded the
    /// response has been forwarded (the barrier, D-017).
    pub(super) fn send_prompt(&self, turn: u64, generation: u64, text: &str) {
        let name = self.cli.name();
        let Some(g) = self.generations.get(&generation) else {
            return;
        };
        let (peer, process, stderr_done, internal, life, log) = (
            g.peer.clone(),
            g.process.clone(),
            g.stderr_done.clone(),
            self.internal_tx.clone(),
            self.life.clone(),
            self.log.clone(),
        );
        let params =
            json!({ "sessionId": self.session.id, "prompt": [{ "type": "text", "text": text }] });
        drop(tokio::spawn(async move {
            let result = peer
                .call::<PromptResult>("session/prompt", params, &life)
                .await;
            if let Ok(Err(e)) = tokio::time::timeout(BARRIER_TIMEOUT, peer.barrier(&life)).await
                && result.is_ok()
            {
                log.note(Dir::Note, &format!("{name}: barrier: {e}"));
            }
            let prompted = match result {
                Ok(r) => Prompted::Answered(r),
                Err(e) => {
                    let stopped = peer.stop_error();
                    let (kind, message) = failure_of(&e, stopped.as_deref());
                    // A CLI whose output could not be read any more still runs.
                    if kind == Some(FailureKind::Crashed) && stopped.is_none() {
                        // stdout can end before stderr is fully copied: wait for the
                        // process to be reaped and for stderr to reach EOF.
                        if let Some(p) = process {
                            let _reaped = tokio::time::timeout(EXIT_WAIT, p.wait()).await;
                        }
                        let _copied =
                            tokio::time::timeout(EXIT_WAIT, stderr_done.cancelled()).await;
                    }
                    Prompted::Failed { message, kind }
                }
            };
            drop(internal.send(Internal::PromptDone { turn, prompted }));
        }));
    }

    pub(crate) fn prompt_done(&mut self, turn: u64, prompted: Prompted) {
        let name = self.cli.name();
        let Some(t) = self.turn.as_mut().filter(|t| t.id == turn) else {
            return;
        };
        let generation = t.generation;
        let stop = t.stop;
        let result = match prompted {
            Prompted::Answered(r) => r,
            Prompted::Failed {
                message,
                kind: known,
            } => {
                let killed = self.generations.get(&generation).is_some_and(|g| g.killed);
                let (kind, message) = match (stop, known) {
                    (Some(stop), _) if killed => (stop, message),
                    (_, Some(FailureKind::Crashed)) => {
                        let tail = self
                            .generations
                            .get(&generation)
                            .map_or_else(String::new, |g| lock(&g.stderr).trim().to_owned());
                        (
                            FailureKind::Crashed,
                            if tail.is_empty() {
                                message
                            } else {
                                format!("{message}: {tail}")
                            },
                        )
                    }
                    (_, Some(kind)) => (kind, message),
                    (_, None) => (classify_error(&message), message),
                };
                let mut f = Failure::new(kind, message);
                f.usage = t.usage;
                return self.end_turn(EventBody::TurnFailed(f));
            }
        };
        t.usage = add_usage(&t.usage, &result.usage());
        let spent = self.cost - t.cost_base;
        if spent > 0.0 {
            t.usage.cost_usd = Some(t.usage.cost_usd.unwrap_or(0.0) + spent);
            t.cost_base = self.cost;
        }
        // A CLI that ends the turn when a request is refused (OpenCode) never shows the
        // agent why: tell it, and let it go on, as a refusal does in Claude Code.
        if result.stop_reason == "cancelled"
            && stop.is_none()
            && !t.interrupting
            && t.resumed_after_refusal < MAX_RESUMES_AFTER_REFUSAL
            && let Some(reason) = t.refused.take()
        {
            t.resumed_after_refusal += 1;
            t.text.clear();
            return self.send_prompt(turn, generation, &after_refusal(&reason));
        }
        if let Some(kind) = stop_failure(&result.stop_reason, stop) {
            let mut f = Failure::new(
                kind,
                format!("{name} ended the turn: {}", result.stop_reason),
            );
            f.usage = t.usage;
            return self.end_turn(EventBody::TurnFailed(f));
        }
        let final_text = t.text.trim().to_owned();
        let mut problem = self.cli.session_problem(&final_text);
        if t.tools.is_empty() {
            problem = problem.or_else(|| self.cli.account_problem(&final_text));
        }
        if let Some((kind, problem)) = problem {
            let mut f = Failure::new(kind, problem);
            f.usage = t.usage;
            return self.end_turn(EventBody::TurnFailed(f));
        }
        let structured = match &t.schema {
            None => None,
            Some(schema) => match validate(schema, &final_text) {
                Ok(doc) => Some(doc),
                // A turn that was stopped is not asked again.
                Err(problem) if t.repairs < MAX_REPAIRS && stop.is_none() && !t.interrupting => {
                    // agy has no native structured output (m1-findings §4).
                    t.repairs += 1;
                    t.text.clear();
                    return self.send_prompt(turn, generation, &schema::repair(&problem));
                }
                Err(problem) => {
                    let mut f = Failure::new(
                        stop.unwrap_or(FailureKind::Protocol),
                        format!("answer does not satisfy the output schema: {problem}"),
                    );
                    f.usage = t.usage;
                    return self.end_turn(EventBody::TurnFailed(f));
                }
            },
        };
        let result = TurnResult {
            final_text,
            structured,
            usage: t.usage,
            denials: t.denials,
            models: self.model.iter().cloned().collect(),
            duration: t.started.elapsed(),
            context_tokens: None,
        };
        self.end_turn(EventBody::TurnCompleted(result));
    }

    /// Clears the turn before sending its terminal event, so a consumer that starts the
    /// next turn as soon as the stream ends never sees `TurnInProgress`.
    pub(crate) fn end_turn(&mut self, body: EventBody) {
        let Some(mut t) = self.turn.take() else {
            return;
        };
        t.perms.cancel();
        t.done.cancel();
        let _ended = t.tx.finish(body);
        for w in t.waiters {
            drop(w.send(Ok(())));
        }
    }

    pub(super) fn interrupt(&mut self, reply: oneshot::Sender<Result<(), Error>>) {
        let Some(t) = self.turn.as_mut() else {
            drop(reply.send(Ok(())));
            return;
        };
        t.stop.get_or_insert(FailureKind::Interrupted);
        t.waiters.push(reply);
        self.begin_interrupt(self.cli.interrupt_wait());
    }

    /// Sends `session/cancel`, answers pending approvals "cancelled" and waits `wait` for
    /// the prompt to return; then the process is killed and the next turn reloads.
    pub(super) fn begin_interrupt(&mut self, wait: Duration) {
        let name = self.cli.name();
        let Some(t) = self.turn.as_mut() else { return };
        if t.interrupting {
            return;
        }
        t.interrupting = true;
        t.perms.cancel();
        let (turn, generation) = (t.id, t.generation);
        if let Some(g) = self.generations.get(&generation) {
            let (peer, log, id) = (g.peer.clone(), self.log.clone(), self.session.id.clone());
            drop(tokio::spawn(async move {
                if let Err(e) = peer
                    .notify("session/cancel", json!({ "sessionId": id }))
                    .await
                    && !matches!(e, linerpc::Error::Closed { .. })
                {
                    log.note(Dir::Note, &format!("{name}: cancel: {e}"));
                }
            }));
        }
        self.after(wait, Internal::InterruptExpired { turn });
    }

    pub(super) async fn shutdown(&mut self) -> Result<(), Error> {
        let name = self.cli.name();
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let close_wait = self.cli.close_wait();
        let mut result = Ok(());
        if let Some(t) = self.turn.as_mut() {
            t.stop.get_or_insert(FailureKind::Interrupted);
            let (turn, generation, interrupting) = (t.id, t.generation, t.interrupting);
            if interrupting {
                // The interrupt under way may wait much longer than a close.
                self.after(close_wait, Internal::InterruptExpired { turn });
            } else {
                self.begin_interrupt(close_wait);
            }
            let deadline = tokio::time::Instant::now() + close_wait * 2 + Duration::from_secs(1);
            let _ended = self
                .wait_until(deadline, |a| a.turn.as_ref().is_none_or(|t| t.id != turn))
                .await;
            self.kill(generation);
        } else if let Some(g) = self.current.and_then(|g| self.generations.get_mut(&g)) {
            g.killed = true;
            if let Some(p) = g.process.clone() {
                // agy exits on EOF within ~50 ms (m1-findings §2).
                if let Err(e) = p
                    .terminate(openchef_procs::DEFAULT_GRACE, &CancellationToken::new())
                    .await
                {
                    result = Err(e.into());
                }
            }
        }
        if let Some(current) = self.current {
            let deadline = tokio::time::Instant::now() + close_wait;
            if !self
                .wait_until(deadline, |a| {
                    a.generations.get(&current).is_none_or(|g| g.routed)
                })
                .await
            {
                result = result.and(Err(start_error(name, "notifications did not drain")));
            }
        }
        self.end_turn(EventBody::TurnFailed(Failure::new(
            FailureKind::Interrupted,
            "session closed",
        )));
        // Nothing of this session outlives close: wait until every process is reaped.
        let processes: Vec<Arc<Process>> = self
            .generations
            .values()
            .filter_map(|g| g.process.clone())
            .collect();
        for p in processes {
            if tokio::time::timeout(close_wait, p.wait()).await.is_err()
                && let Err(e) = p.terminate(Duration::ZERO, &CancellationToken::new()).await
            {
                result = result.and(Err(e.into()));
            }
        }
        self.life.cancel();
        if let Some(file) = self.mcp_config.take()
            && let Err(e) = file.remove()
        {
            self.log
                .note(Dir::Note, &format!("{name}: remove mcp config: {e}"));
        }
        if let Some(e) = self.log.error() {
            result = result.and(Err(start_error(name, format!("raw log: {e}"))));
        }
        result
    }
}

/// What a failed `session/prompt` was, and what to say of it: the process went away, or
/// its answer had another shape; `None` for an error the CLI answered with, which its
/// words tell apart. `stopped` is why reading a CLI that still runs was given up.
fn failure_of(e: &linerpc::Error, stopped: Option<&str>) -> (Option<FailureKind>, String) {
    use linerpc::Error as E;
    match e {
        E::Closed { .. } | E::Write { .. } => (
            Some(FailureKind::Crashed),
            stopped.map_or_else(|| e.to_string(), |why| format!("session/prompt: {why}")),
        ),
        E::Decode { .. } => (Some(FailureKind::Protocol), e.to_string()),
        E::Rpc { .. } | E::Cancelled { .. } => (None, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{FailureKind, failure_of, linerpc};

    /// A CLI that died before it read the prompt crashed as one that died after it: the
    /// engine goes on with it again. An answer of another shape is a protocol error.
    #[test]
    fn a_failed_prompt_says_what_it_was() {
        let method = || "session/prompt".to_owned();
        let write = linerpc::Error::Write {
            method: method(),
            source: std::io::ErrorKind::BrokenPipe.into(),
        };
        let decode = linerpc::Error::Decode {
            method: method(),
            message: "missing field".into(),
        };
        let closed = linerpc::Error::Closed { method: method() };
        // The error names the method itself: `session/prompt: session/prompt: …` was seen.
        assert_eq!(failure_of(&closed, None).1, closed.to_string());
        assert_eq!(failure_of(&write, None).0, Some(FailureKind::Crashed));
        assert_eq!(failure_of(&decode, None).0, Some(FailureKind::Protocol));
        assert_eq!(
            failure_of(&closed, Some("message exceeds 64 bytes")),
            (
                Some(FailureKind::Crashed),
                "session/prompt: message exceeds 64 bytes".to_owned()
            )
        );
    }
}
