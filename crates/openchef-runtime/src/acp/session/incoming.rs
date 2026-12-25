//! The agent's `session/update` notifications for the running turn.

use serde_json::Value;

use super::{Actor, TurnState};
use crate::acp::protocol::{UpdateParams, signature, tool_name};
use crate::cursor::cli;
use crate::rawlog::Dir;
use crate::{EventBody, ToolCall};

impl Actor {
    pub(super) fn active(&mut self, generation: u64) -> Option<&mut TurnState> {
        self.turn.as_mut().filter(|t| t.generation == generation)
    }

    pub(crate) fn on_update(&mut self, generation: u64, raw: &Value) {
        let name = self.cli.name();
        let p: UpdateParams = match serde_json::from_value(raw.clone()) {
            Ok(p) => p,
            Err(e) => {
                return self
                    .log
                    .note(Dir::Note, &format!("{name}: undecodable update: {e}"));
            }
        };
        if !p.session_id.is_empty() && p.session_id != self.session.id {
            return; // another session
        }
        let ask_user = self.ask_user_name().map(str::to_owned);
        let cursor_cli = self.cli.is_cursor_cli();
        if p.update.kind == "usage_update"
            && let Some(usd) = p.update.cost_usd()
        {
            // A killed process may still report the cost of the session it had.
            if self.generations.get(&generation).is_some_and(|g| g.killed) {
                return;
            }
            // A new process (after a crash) counts from zero again.
            if usd < self.cost
                && let Some(t) = self.turn.as_mut()
            {
                t.cost_base = 0.0;
            }
            self.cost = usd;
            return;
        }
        let Some(t) = self.active(generation) else {
            return;
        }; // outside any turn
        let mut u = p.update;
        match u.kind.as_str() {
            "agent_message_chunk" => {
                let text = u.chunk_text();
                if !text.is_empty() {
                    t.text.push_str(text);
                    t.tx.emit(EventBody::Text(text.to_owned()));
                }
            }
            "tool_call" | "tool_call_update" => {
                if cursor_cli {
                    let known = t.calls.entry(u.tool_call_id.clone()).or_default();
                    cli::merge(known, u);
                    u = known.clone();
                    cli::describe(&mut u);
                    if cli::is_waiting(&u) {
                        t.text.clear();
                        return; // reported once it says what it does
                    }
                }
                // A tool call is reported once; agent text before it is not the answer.
                if !u.tool_call_id.is_empty() && t.tools.insert(u.tool_call_id.clone()) {
                    t.text.clear();
                    let name = tool_name(u.tool(), &u.tool_kind, &u.raw_input, ask_user.as_deref());
                    let signature = signature(&name, &u.raw_input);
                    t.tx.emit(EventBody::ToolCall(ToolCall {
                        id: u.tool_call_id.clone(),
                        name,
                        input: u.raw_input.clone(),
                        signature,
                    }));
                }
                if u.kind == "tool_call_update"
                    && (u.status == "completed" || u.status == "failed")
                    && t.results.insert(u.tool_call_id.clone())
                {
                    let mut result = u.result();
                    // Cursor CLI ends a refused call, and a write it could not make, as
                    // `completed` without output (D-107).
                    let problem = t.refused_calls.remove(&u.tool_call_id).or_else(|| {
                        (cursor_cli && cli::made_no_change(&u))
                            .then(|| "the file was not changed".to_owned())
                    });
                    if let Some(problem) = problem.filter(|_| result.output.is_empty()) {
                        result.is_error = true;
                        result.output = problem;
                    }
                    t.tx.emit(EventBody::ToolResult(result));
                }
            }
            _ => {}
        }
    }
}
