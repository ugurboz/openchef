//! One turn: record it, send it, stream its events and enforce the turn limits.

use std::pin::pin;

use openchef_core::{Attempt, TurnKind, TurnStatus};
use openchef_runtime::{BoxFuture, EventBody, Failure, FailureKind, TurnInput};
use tokio_util::sync::CancellationToken;

use crate::engine::{Error, Run};
use crate::events::EventKind;
use crate::router::Agent;
use crate::session::Live;

/// Awaits an optional future; never completes when there is none.
/// How a notice about a swapped model starts; Chef is told of such a notice.
pub const MODEL_SWAP: &str = "asked for model ";

/// Why a turn's models do not include the one asked for (#497 idea c): a CLI may
/// replace a model it cannot serve without saying so. `None` when one of them matches
/// (Claude Code also calls a small model for its own chores) or the CLI reports none.
pub(crate) fn model_swap(want: &str, served: &[String]) -> Option<String> {
    let bare = |m: &str| -> String {
        let m = m.split_once('(').map_or(m, |(id, _)| id).trim();
        let m = m.split_once(':').map_or(m, |(id, _)| id);
        m.rsplit_once('/')
            .map_or(m, |(_, id)| id)
            .to_ascii_lowercase()
    };
    let w = bare(want);
    if served.is_empty()
        || w.is_empty()
        || served.iter().any(|m| {
            let m = bare(m);
            m.contains(&w) || w.contains(&m)
        })
    {
        return None;
    }
    Some(format!(
        "{MODEL_SWAP}{want}, but the turn ran on {}",
        served.join(", ")
    ))
}

async fn poll_optional<F: Future + Unpin>(f: &mut Option<F>) -> F::Output {
    match f {
        Some(f) => f.await,
        None => std::future::pending().await,
    }
}

/// How a turn ended from the engine's point of view.
#[derive(Debug)]
pub(crate) enum TurnEnd {
    /// The turn completed with this result.
    Completed(Box<openchef_runtime::TurnResult>),
    /// The CLI reported a failure.
    Failed(Failure),
    /// OpenChef interrupted a tool-call loop.
    Loop,
    /// OpenChef interrupted an idle or overlong turn.
    Stall(String),
    /// Chef gave the attempt an order (D-046); the turn was not sent or was stopped.
    Steered(crate::steer::Order),
}

impl Run<'_> {
    /// Records a turn, sends it, streams its events and enforces a turn timeout, an
    /// idle timeout and loop detection, each of which interrupts the turn. A shutdown
    /// interrupts the turn and returns [`Error::Shutdown`], leaving the turn recorded as
    /// sent so recovery retries it.
    pub(crate) async fn run_turn(
        &self,
        live: &mut Live,
        a: &Attempt,
        agent: &Agent,
        kind: TurnKind,
        msg: &str,
        schema: Option<&serde_json::Value>,
    ) -> Result<TurnEnd, Error> {
        let lim = self.e.cfg.limits;
        // An order left before the turn: a message joins the prompt; a restart or a
        // reassignment ends the attempt before anything is sent.
        let noted;
        let msg = match self.e.board.take(a.id) {
            Some(crate::steer::Order::Message(text)) => {
                noted = crate::prompts::chef_note(msg, &text);
                noted.as_str()
            }
            Some(order) => return Ok(TurnEnd::Steered(order)),
            None => msg,
        };
        let row = self.store().begin_turn(live.row, kind, msg).await?;
        // The turn's deadline: adapters report a cancelled turn as `timeout`.
        let deadline = CancellationToken::new();
        let timer = {
            let (deadline, timeout) = (deadline.clone(), lim.turn_timeout);
            tokio::spawn(async move {
                tokio::time::sleep(timeout).await;
                deadline.cancel();
            })
        };
        let result = self
            .stream_turn(live, a, agent, msg, schema, &deadline)
            .await;
        timer.abort();
        let end = result?;
        let (status, outcome) = match &end {
            TurnEnd::Completed(_) => (TurnStatus::Completed, "completed".to_owned()),
            TurnEnd::Failed(f) => (TurnStatus::Failed, f.kind.as_str().to_owned()),
            TurnEnd::Loop => (TurnStatus::Interrupted, "loop".to_owned()),
            TurnEnd::Stall(why) => (TurnStatus::Interrupted, format!("stall: {why}")),
            TurnEnd::Steered(_) => (TurnStatus::Interrupted, "steered by Chef".to_owned()),
        };
        self.store().end_turn(row.id, status, &outcome).await?;
        if let (TurnEnd::Completed(r), Some(want)) = (&end, agent.model.as_deref())
            && let Some(note) = model_swap(want, &r.models)
        {
            self.notice(a.step_index, Some(a.id), note);
        }
        Ok(end)
    }

    #[allow(clippy::too_many_lines, reason = "one select loop with its exits")]
    async fn stream_turn(
        &self,
        live: &mut Live,
        a: &Attempt,
        agent: &Agent,
        msg: &str,
        schema: Option<&serde_json::Value>,
        deadline: &CancellationToken,
    ) -> Result<TurnEnd, Error> {
        let lim = self.e.cfg.limits;
        let board = std::sync::Arc::clone(&self.e.board);
        let input = TurnInput {
            text: msg.to_owned(),
            output_schema: schema.cloned(),
        };
        let mut rx = match live.session.turn(input, deadline.clone()).await {
            Ok(rx) => rx,
            Err(e) => {
                return Ok(TurnEnd::Failed(Failure::new(
                    FailureKind::Crashed,
                    e.to_string(),
                )));
            }
        };
        let mut idle = pin!(tokio::time::sleep(lim.idle_timeout));
        let mut stop_by = pin!(tokio::time::sleep(lim.stop_wait));
        // Set once OpenChef interrupts: why, and the interrupt call, which runs beside
        // the event stream (some adapters return only once the turn has ended).
        let mut stopped: Option<TurnEnd> = None;
        let mut interrupting: Option<BoxFuture<'_, Result<(), openchef_runtime::Error>>> = None;
        let mut shutting_down = false;
        let (mut last_signature, mut repeats) = (String::new(), 0_u32);
        let mut terminal: Option<EventBody> = None;
        let session = &mut live.session;
        let mut session_slot = Some(session);
        let mut interrupt =
            |why: TurnEnd,
             stopped: &mut Option<TurnEnd>,
             stop_by: &mut std::pin::Pin<&mut tokio::time::Sleep>| {
                if stopped.is_some() {
                    return None;
                }
                *stopped = Some(why);
                stop_by
                    .as_mut()
                    .reset(tokio::time::Instant::now() + lim.stop_wait);
                session_slot.take().map(|s| s.interrupt())
            };
        loop {
            // Registered before the board is read, so an order posted in between wakes it.
            let posted = board.posted();
            tokio::pin!(posted);
            posted.as_mut().enable();
            if stopped.is_none()
                && let Some(order) = board.take(a.id)
                && let Some(f) = interrupt(TurnEnd::Steered(order), &mut stopped, &mut stop_by)
            {
                interrupting = Some(f);
            }
            tokio::select! {
                () = &mut posted, if stopped.is_none() => {}
                event = rx.recv() => {
                    let Some(event) = event else { break };
                    let mut ev = self.event(EventKind::Agent);
                    ev.step = Some(a.step_index);
                    ev.attempt = Some(a.id);
                    ev.agent = Some(agent.name.clone());
                    ev.runtime = Some(event.clone());
                    ev.model.clone_from(&agent.model);
                    self.publish(ev);
                    if event.is_terminal() {
                        terminal = Some(event.body);
                        break;
                    }
                    idle.as_mut().reset(tokio::time::Instant::now() + lim.idle_timeout);
                    if let EventBody::ToolCall(call) = &event.body {
                        if !call.signature.is_empty() && call.signature == last_signature {
                            repeats += 1;
                        } else {
                            last_signature.clone_from(&call.signature);
                            repeats = 1;
                        }
                        if repeats >= lim.loop_repeats
                            && let Some(f) = interrupt(TurnEnd::Loop, &mut stopped, &mut stop_by)
                        {
                            interrupting = Some(f);
                        }
                    }
                }
                () = &mut idle, if stopped.is_none() => {
                    // Waiting for a person's decision is not a stall: the request's own
                    // expiry ends that wait (#171). A store error falls back to the stall.
                    if self
                        .store()
                        .waiting_on(&self.task.id, &agent.name)
                        .await
                        .unwrap_or(false)
                    {
                        idle.as_mut().reset(tokio::time::Instant::now() + lim.idle_timeout);
                        continue;
                    }
                    let why = TurnEnd::Stall(format!("no activity for {:?}", lim.idle_timeout));
                    if let Some(f) = interrupt(why, &mut stopped, &mut stop_by) {
                        interrupting = Some(f);
                    }
                }
                () = self.shutdown.cancelled(), if !shutting_down => {
                    shutting_down = true;
                    let why = TurnEnd::Stall("OpenChef is shutting down".into());
                    if let Some(f) = interrupt(why, &mut stopped, &mut stop_by) {
                        interrupting = Some(f);
                    }
                }
                result = poll_optional(&mut interrupting), if interrupting.is_some() => {
                    interrupting = None;
                    if let Err(e) = result
                        && !matches!(e, openchef_runtime::Error::SessionClosed)
                    {
                        self.notice(a.step_index, Some(a.id), format!("interrupt failed: {e}"));
                    }
                }
                () = &mut stop_by, if stopped.is_some() => {
                    if shutting_down {
                        return Err(Error::Shutdown);
                    }
                    // The CLI ignored the interrupt; the caller closes (kills) the session.
                    return Ok(TurnEnd::Failed(Failure::new(FailureKind::Crashed, "the agent did not stop after an interrupt")));
                }
            }
        }
        drop(interrupting);
        if shutting_down {
            return Err(Error::Shutdown);
        }
        Ok(match (terminal, stopped) {
            (None, _) => TurnEnd::Failed(Failure::new(
                FailureKind::Protocol,
                "the turn ended without a result",
            )),
            // Completed despite an interrupt: the work is done; verification decides.
            // Chef's order waits for the next turn, if verification asks for one.
            (Some(EventBody::TurnCompleted(r)), why) => {
                if let Some(TurnEnd::Steered(order)) = why {
                    board.post(a.id, order);
                }
                TurnEnd::Completed(Box::new(r))
            }
            (Some(_), Some(why)) => why,
            (Some(EventBody::TurnFailed(f)), None)
                if f.kind == FailureKind::Timeout && deadline.is_cancelled() =>
            {
                TurnEnd::Stall(format!("the turn took longer than {:?}", lim.turn_timeout))
            }
            (Some(EventBody::TurnFailed(f)), None) => TurnEnd::Failed(f),
            (
                Some(
                    EventBody::Text(_)
                    | EventBody::ToolCall(_)
                    | EventBody::ToolResult(_)
                    | EventBody::Quota(_),
                ),
                None,
            ) => TurnEnd::Failed(Failure::new(
                FailureKind::Unknown,
                "the turn failed without details",
            )),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::model_swap;

    fn served(m: &[&str]) -> Vec<String> {
        m.iter().map(|s| (*s).to_owned()).collect()
    }

    /// #497 c: a model the CLI swapped is noted; an alias, a provider prefix, a
    /// variant suffix or a helper model next to the asked one are not.
    #[test]
    fn a_swapped_model_is_noted() {
        assert_eq!(
            model_swap("opus", &served(&["claude-opus-5-5", "claude-haiku-4-5"])),
            None
        );
        assert_eq!(
            model_swap(
                "openai/gpt-oss-120b:free(openai)",
                &served(&["openai/gpt-oss-120b"])
            ),
            None
        );
        assert_eq!(model_swap("gpt-6-luna", &[]), None, "nothing reported");
        assert_eq!(
            model_swap("gemini-3.8-pro", &served(&["gemini-3.8-flash"])).as_deref(),
            Some("asked for model gemini-3.8-pro, but the turn ran on gemini-3.8-flash")
        );
    }
}
