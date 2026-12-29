//! The lines the CLI writes: assistant and user messages and the turn's result.

use serde_json::Value;

use super::{Actor, TurnState};
use crate::claude::protocol::{
    ControlResponse, Envelope, POWERSHELL_TOOL, ResultMessage, STRUCTURED_OUTPUT_TOOL, blocks,
    context_of, normalized, quota_signal, signature, text_delta, tool_result_text,
};
use crate::rawlog::Dir;
use crate::{EventBody, Failure, FailureKind, ToolCall, ToolResult};

/// Why a confined session without the `PowerShell` tool stops.
const NO_POWERSHELL: &str = "in the sandbox on Windows Claude Code runs commands with its \
    PowerShell tool, and this version does not have it; run `claude update`, then try again";

impl Actor {
    pub(super) fn active(&mut self, generation: u64) -> Option<&mut TurnState> {
        self.turn.as_mut().filter(|t| t.generation == generation)
    }

    pub(crate) fn dispatch(&mut self, generation: u64, line: &Value) {
        let env: Envelope = match serde_json::from_value(line.clone()) {
            Ok(env) => env,
            Err(e) => {
                return self
                    .log
                    .note(Dir::Note, &format!("claude: protocol error: {e}"));
            }
        };
        match env.kind.as_str() {
            "control_response" => {
                if let Ok(body) = serde_json::from_value::<ControlResponse>(env.response.clone())
                    && let Some(slot) = self.controls.get_mut(&body.request_id)
                {
                    *slot = Some(body);
                }
            }
            "control_request" => self.on_control_request(generation, &env),
            "control_cancel_request" => {
                if let Some(token) = self
                    .generations
                    .get(&generation)
                    .and_then(|g| g.perms.get(&env.request_id))
                {
                    token.cancel();
                }
            }
            "stream_event" if !env.is_subagent() => {
                if let Some(text) = text_delta(&env.event)
                    && let Some(t) = self.active(generation)
                {
                    t.tx.emit(EventBody::Text(text.to_owned()));
                }
            }
            // A subagent at work is the turn at work: its tool calls show that (D-135).
            // Its text is not the answer, nor its context the session's.
            "assistant" if !env.is_subagent() || self.spec.own_setup.is_some() => {
                self.on_assistant(generation, &env.message, env.is_subagent());
            }
            "user" if env.is_replay => {
                if let Some(t) = self.active(generation) {
                    let _read = t.unread.remove(&env.uuid);
                }
            }
            "user" if !env.is_subagent() => self.on_user(generation, &env.message),
            "rate_limit_event" => {
                if let Some(signal) = quota_signal(&env.rate_limit_info) {
                    self.quota = Some(signal.clone());
                    if let Some(t) = self.active(generation) {
                        t.tx.emit(EventBody::Quota(signal));
                    }
                }
            }
            "result" => self.on_result(generation, line),
            "system" if env.subtype == "init" => self.on_init(generation, &env.tools),
            _ => {}
        }
    }

    /// Stops a session that was to get the `PowerShell` tool and has none (D-129): an older
    /// Claude Code would spend quota without being able to run a command.
    fn on_init(&mut self, generation: u64, tools: &Value) {
        let missing = tools
            .as_array()
            .is_some_and(|t| !t.iter().any(|t| t == POWERSHELL_TOOL));
        if !missing || !self.powershell() || self.active(generation).is_none() {
            return;
        }
        self.kill(generation);
        self.end_turn(EventBody::TurnFailed(Failure::new(
            FailureKind::Unknown,
            NO_POWERSHELL,
        )));
    }

    pub(super) fn on_assistant(&mut self, generation: u64, message: &Value, subagent: bool) {
        let Some(t) = self.active(generation) else {
            return;
        };
        if let Some(n) = context_of(message).filter(|_| !subagent) {
            t.context = Some(n);
        }
        for b in blocks(message) {
            if b.kind != "tool_use" || b.id.is_empty() {
                continue;
            }
            if b.name == STRUCTURED_OUTPUT_TOOL {
                let _new = t.skip.insert(b.id);
                continue;
            }
            if t.skip.contains(&b.id) || !t.tools.insert(b.id.clone()) {
                continue; // repeated, as with partial messages
            }
            let (name, input) = normalized(&b.name, &b.input);
            let signature = signature(&name, &input);
            t.tx.emit(EventBody::ToolCall(ToolCall {
                id: b.id,
                name,
                input,
                signature,
            }));
        }
    }

    pub(super) fn on_user(&mut self, generation: u64, message: &Value) {
        let Some(t) = self.active(generation) else {
            return;
        };
        for b in blocks(message) {
            if b.kind != "tool_result" || t.skip.contains(&b.tool_use_id) {
                continue;
            }
            let output = tool_result_text(&b.content);
            t.tx.emit(EventBody::ToolResult(ToolResult {
                id: b.tool_use_id,
                is_error: b.is_error,
                output,
            }));
        }
    }

    /// Ends the turn whose ordinal matches the result (D-009); any other result is stale
    /// (e.g. the late result of an interrupted turn) and is ignored.
    pub(super) fn on_result(&mut self, generation: u64, line: &Value) {
        let r: ResultMessage = match serde_json::from_value(line.clone()) {
            Ok(r) => r,
            Err(e) => {
                return self
                    .log
                    .note(Dir::Note, &format!("claude: undecodable result: {e}"));
            }
        };
        let Some(g) = self.generations.get_mut(&generation) else {
            return;
        };
        let index = r.result_index.unwrap_or(g.results);
        g.results += 1;
        self.started = true; // a result means Claude has a transcript for this id
        let matches = self
            .turn
            .as_ref()
            .is_some_and(|t| t.generation == generation && t.ordinal == index);
        if !matches {
            return self.log.note(
                Dir::Note,
                &format!("claude: ignoring result {index} (no matching turn)"),
            );
        }
        let stop = self.turn.as_ref().and_then(|t| t.stop);
        let mut body = r.outcome(stop, self.quota.as_ref());
        let unread = self.turn.as_ref().is_some_and(|t| !t.unread.is_empty());
        if let EventBody::TurnCompleted(done) = &mut body {
            if unread {
                // Claude goes on by itself with the messages it has not read: this turn
                // ends with that result.
                if let Some(t) = &mut self.turn {
                    t.ordinal = index + 1;
                }
                if let Some(g) = self.generations.get_mut(&generation) {
                    g.written += 1;
                }
                return;
            }
            done.context_tokens = self.turn.as_ref().and_then(|t| t.context);
        } else if unread {
            // Claude may still answer them: the next turn starts a process of its own.
            self.respawn = true;
        }
        self.end_turn(body);
    }
}
