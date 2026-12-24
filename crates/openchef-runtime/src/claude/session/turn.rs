//! Turn bookkeeping and cancellation: starting and ending a turn, interrupting it and
//! shutting the session down.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use openchef_procs::Process;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{Actor, Internal, TurnState, start_error};
use crate::claude::protocol::{added_message, user_message};
use crate::rawlog::Dir;
use crate::{Error, EventBody, Failure, FailureKind, TurnEvents, TurnInput, TurnSender};

impl Actor {
    pub(super) async fn start_turn(
        &mut self,
        input: TurnInput,
        cancel: CancellationToken,
    ) -> Result<TurnEvents, Error> {
        if self.closed {
            return Err(Error::SessionClosed);
        }
        if self.turn.is_some() {
            return Err(Error::TurnInProgress);
        }
        let old = self.current;
        let old_done = old
            .and_then(|g| self.generations.get(&g))
            .is_none_or(|g| g.done);
        let need_spawn = self.respawn || old_done || self.schema != input.output_schema;
        if !need_spawn
            && let Some(g) = old.and_then(|g| self.generations.get(&g))
            && g.written > g.results
        {
            // A live process still owes a result (D-009); a new message would be
            // credited with it.
            return Err(Error::TurnInProgress);
        }
        if need_spawn {
            if let Some(g) = old
                && !old_done
            {
                self.kill(g);
            }
            self.spawn(input.output_schema.clone(), true).await?;
        }
        let Some(generation) = self.current else {
            return Err(Error::SessionClosed);
        };
        let (tx, rx) = TurnSender::new();
        let ordinal = self.generations.get(&generation).map_or(0, |g| g.written);
        if let Some(g) = self.generations.get_mut(&generation) {
            g.written += 1;
        }
        self.next_turn += 1;
        let id = self.next_turn;
        let done = CancellationToken::new();
        let mut state = TurnState {
            id,
            generation,
            ordinal,
            tx,
            stop: None,
            tools: HashSet::new(),
            skip: HashSet::new(),
            unread: HashSet::new(),
            done: done.clone(),
            context: None,
        };
        if let Some(q) = &self.quota {
            state.tx.emit(EventBody::Quota(q.clone())); // the latest known signal opens the turn
        }
        self.turn = Some(state);
        self.write(generation, &user_message(&input.text));
        let internal = self.internal_tx.clone();
        drop(tokio::spawn(async move {
            tokio::select! {
                () = cancel.cancelled() => drop(internal.send(Internal::TurnCancelled { turn: id })),
                () = done.cancelled() => {}
            }
        }));
        Ok(rx)
    }

    /// Adds a message to the running turn: Claude reads it at its next step, or right
    /// after the answer it is writing. `false` without a turn that goes on.
    pub(crate) fn add(&mut self, text: &str) -> bool {
        let Some(t) = self.turn.as_mut().filter(|t| t.stop.is_none()) else {
            return false;
        };
        let id = uuid::Uuid::new_v4().to_string();
        let generation = t.generation;
        let message = added_message(text, &id);
        let _new = t.unread.insert(id);
        self.write(generation, &message);
        true
    }

    /// Clears the turn before sending its terminal event, so a consumer that starts the
    /// next turn as soon as the stream ends never sees `TurnInProgress`.
    pub(super) fn end_turn(&mut self, body: EventBody) {
        if let Some(mut t) = self.turn.take() {
            t.done.cancel();
            let _ended = t.tx.finish(body);
        }
    }

    pub(super) fn stop_kind(&self) -> FailureKind {
        self.turn
            .as_ref()
            .and_then(|t| t.stop)
            .unwrap_or(FailureKind::Interrupted)
    }

    /// Asks Claude to stop and waits up to `wait` for the owed result. If it does not
    /// come, or the message was still queued (D-012), the process is killed and the next
    /// turn starts a new one with `--resume`.
    pub(super) async fn interrupt_current(
        &mut self,
        why: FailureKind,
        wait: Duration,
    ) -> Result<(), Error> {
        let Some(t) = self.turn.as_mut() else {
            return Ok(());
        };
        t.stop.get_or_insert(why);
        let (turn, generation) = (t.id, t.generation);
        let deadline = Instant::now() + wait;
        self.cancel_permissions(generation);
        let response = self.control(generation, "interrupt", wait).await;
        if self.turn.as_ref().is_none_or(|t| t.id != turn) {
            return Ok(());
        }
        if response.as_ref().is_ok_and(|r| r.still_queued() > 0) {
            self.kill(generation);
            let kind = self.stop_kind();
            self.end_turn(EventBody::TurnFailed(Failure::new(
                kind,
                "turn interrupted before Claude started it; process replaced",
            )));
            return Ok(());
        }
        if self
            .wait_until(deadline, |a| a.turn.as_ref().is_none_or(|t| t.id != turn))
            .await
        {
            return Ok(());
        }
        self.kill(generation);
        let kind = self.stop_kind();
        self.end_turn(EventBody::TurnFailed(Failure::new(
            kind,
            "turn did not stop after interrupt; process killed",
        )));
        Ok(())
    }

    pub(super) fn cancel_permissions(&self, generation: u64) {
        if let Some(g) = self.generations.get(&generation) {
            for token in g.perms.values() {
                token.cancel();
            }
        }
    }

    /// D-010: with a turn in flight, Claude would finish it after EOF and keep writing to
    /// the worktree; give it `close_wait` to stop, then kill without further grace.
    pub(super) async fn shutdown(&mut self) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let close_wait = self.options.close_wait;
        if let Some(generation) = self.turn.as_ref().map(|t| t.generation) {
            drop(
                self.interrupt_current(FailureKind::Interrupted, close_wait)
                    .await,
            );
            self.kill(generation);
        } else if let Some(g) = self.current.and_then(|g| self.generations.get_mut(&g)) {
            g.killed = true;
            if let Some(p) = &g.process {
                let p = Arc::clone(p);
                drop(tokio::spawn(async move {
                    p.terminate(openchef_procs::DEFAULT_GRACE, &CancellationToken::new())
                        .await
                }));
            }
        }
        let mut result = Ok(());
        if let Some(current) = self.current {
            let deadline = Instant::now() + close_wait;
            // Slow output after a kill is not a failure (busy Windows hosts): the reaping
            // below is what guarantees nothing outlives close.
            if !self
                .wait_until(deadline, |a| {
                    a.generations.get(&current).is_none_or(|g| g.done)
                })
                .await
            {
                self.kill(current);
            }
        }
        // Output closing is not the process being gone: wait until every generation is
        // reaped, so nothing of this session outlives close.
        let processes: Vec<Arc<Process>> = self
            .generations
            .values()
            .filter_map(|g| g.process.clone())
            .collect();
        for p in processes {
            if tokio::time::timeout(close_wait, p.wait()).await.is_err()
                && let Err(e) = p.terminate(Duration::ZERO, &CancellationToken::new()).await
            {
                result = result.and(Err(start_error(format!("kill: {e}"))));
            }
        }
        self.end_turn(EventBody::TurnFailed(Failure::new(
            FailureKind::Interrupted,
            "session closed",
        )));
        self.life.cancel();
        if let Some(file) = self.mcp_config.take()
            && let Err(e) = file.remove()
        {
            self.log
                .note(Dir::Note, &format!("claude: remove mcp config: {e}"));
        }
        if let Some(e) = self.log.error() {
            result = result.and(Err(start_error(format!("raw log: {e}"))));
        }
        result
    }
}
