//! Codex's notifications: the items, deltas and completion of the running turn.

use std::time::Duration;

use super::{Actor, TurnState, parse};
use crate::codex::protocol::{
    DeltaNotification, ErrorNotification, ItemNotification, RateLimits, TokenUsageNotification,
    TurnCompletedNotification, TurnStartedNotification,
};
use crate::linerpc::Notification;
use crate::{EventBody, Failure, FailureKind, TurnResult};

impl Actor {
    /// The active turn if a notification scoped to `thread`/`turn` belongs to it. While
    /// the turn id is unknown, turn-scoped notifications are held back rather than
    /// guessed at: after a resume Codex can still send some for the previous turn.
    pub(super) fn current(
        &mut self,
        n: &Notification,
        thread: &str,
        turn: &str,
    ) -> Option<&mut TurnState> {
        if thread != self.session.id || self.ended.iter().any(|id| id == turn) {
            return None;
        }
        let t = self.turn.as_mut()?;
        match &t.codex_id {
            None => {
                if !turn.is_empty() {
                    t.early.push(n.clone());
                }
                None
            }
            Some(id) if !turn.is_empty() && turn != id => None,
            Some(_) => Some(t),
        }
    }

    pub(crate) fn on_notification(&mut self, n: &Notification) {
        match n.method.as_str() {
            "account/rateLimits/updated" => {
                let Some(p) = parse::<RateLimits>(&n.params) else {
                    return;
                };
                self.limits.merge(p.rate_limits);
                if let (Some(t), Some(signal)) = (self.turn.as_mut(), self.limits.signal()) {
                    t.tx.emit(EventBody::Quota(signal));
                }
            }
            "item/agentMessage/delta" => {
                let Some(p) = parse::<DeltaNotification>(&n.params) else {
                    return;
                };
                if !p.delta.is_empty()
                    && let Some(t) = self.current(n, &p.thread_id, &p.turn_id)
                {
                    t.tx.emit(EventBody::Text(p.delta));
                }
            }
            "item/started" => {
                let Some(p) = parse::<ItemNotification>(&n.params) else {
                    return;
                };
                if p.item.kind == "fileChange" {
                    drop(self.items.insert(p.item.id.clone(), p.item.paths()));
                }
                if p.item.kind == "commandExecution" {
                    let _new = self.commands.insert(p.item.id.clone());
                }
                if let Some(t) = self.current(n, &p.thread_id, &p.turn_id)
                    && let Some(call) = p.item.tool_call()
                {
                    t.tx.emit(EventBody::ToolCall(call));
                }
            }
            "item/completed" => {
                let Some(p) = parse::<ItemNotification>(&n.params) else {
                    return;
                };
                let _ran = self.commands.remove(&p.item.id);
                let Some(t) = self.current(n, &p.thread_id, &p.turn_id) else {
                    return;
                };
                if p.item.kind == "agentMessage" {
                    if p.item.phase.is_empty() || p.item.phase == "final_answer" {
                        t.final_text = p.item.text;
                    }
                } else if let Some(result) = p.item.tool_result() {
                    t.tx.emit(EventBody::ToolResult(result));
                }
            }
            "thread/tokenUsage/updated" => {
                let Some(p) = parse::<TokenUsageNotification>(&n.params) else {
                    return;
                };
                if let Some(t) = self.current(n, &p.thread_id, &p.turn_id) {
                    let u = p.token_usage;
                    t.usage_base.get_or_insert(u.total.minus(u.last));
                    t.usage_last = u.total;
                    t.context = Some(u.last.prompt());
                }
            }
            "error" => {
                let Some(p) = parse::<ErrorNotification>(&n.params) else {
                    return;
                };
                if !p.will_retry
                    && let Some(t) = self.current(n, &p.thread_id, &p.turn_id)
                {
                    t.last_error = Some(p.error);
                }
            }
            "turn/started" => {
                let Some(p) = parse::<TurnStartedNotification>(&n.params) else {
                    return;
                };
                if !p.turn.id.is_empty()
                    && p.thread_id == self.session.id
                    && !self.ended.contains(&p.turn.id)
                    && let Some(turn) = self.turn.as_ref().map(|t| t.id)
                {
                    self.adopt_turn_id(turn, &p.turn.id);
                }
            }
            "turn/completed" => {
                let Some(p) = parse::<TurnCompletedNotification>(&n.params) else {
                    return;
                };
                let (thread, turn) = (p.thread_id.clone(), p.turn.id.clone());
                // An id-less completion answers an interrupt sent before the id was known;
                // it belongs to a turn already ended by its deadline, never to a later one.
                if !turn.is_empty() && self.current(n, &thread, &turn).is_some() {
                    let body = self.completion(&p);
                    self.end_turn(body);
                }
            }
            _ => {}
        }
    }

    pub(super) fn completion(&self, p: &TurnCompletedNotification) -> EventBody {
        let Some(t) = &self.turn else {
            return EventBody::TurnFailed(Failure::new(FailureKind::Protocol, "no turn"));
        };
        let usage = t.usage();
        let duration = p
            .turn
            .duration_ms
            .map_or_else(|| t.started.elapsed(), Duration::from_millis);
        match p.turn.status.as_str() {
            "completed" => {
                let structured = if t.want_schema {
                    serde_json::from_str(&t.final_text).ok()
                } else {
                    None
                };
                EventBody::TurnCompleted(TurnResult {
                    final_text: t.final_text.clone(),
                    structured,
                    usage,
                    denials: t.denials,
                    models: Vec::new(),
                    duration,
                    context_tokens: t.context,
                })
            }
            "interrupted" => {
                let mut f = Failure::new(
                    t.stop.unwrap_or(FailureKind::Interrupted),
                    "turn interrupted",
                );
                f.usage = usage;
                EventBody::TurnFailed(f)
            }
            status => {
                let mut f = match p.turn.error.as_ref().or(t.last_error.as_ref()) {
                    Some(e) => e.failure(),
                    None => Failure::new(
                        FailureKind::Unknown,
                        format!("turn ended with status {status}"),
                    ),
                };
                f.usage = usage;
                if matches!(
                    f.kind,
                    FailureKind::QuotaExhausted | FailureKind::RateLimited
                ) {
                    f.resets_at = self.limits.earliest_reset();
                }
                EventBody::TurnFailed(f)
            }
        }
    }
}
