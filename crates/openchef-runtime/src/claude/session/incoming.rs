//! The lines the CLI writes: assistant and user messages and the turn's result.

use serde_json::Value;

use super::{Actor, TurnState};
use crate::claude::protocol::{
    ControlResponse, Envelope, ResultMessage, STRUCTURED_OUTPUT_TOOL, blocks, context_of,
    quota_signal, signature, text_delta, tool_result_text,
};
use crate::rawlog::Dir;
use crate::{EventBody, ToolCall, ToolResult};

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
            "assistant" if !env.is_subagent() => self.on_assistant(generation, &env.message),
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
            _ => {}
        }
    }

    pub(super) fn on_assistant(&mut self, generation: u64, message: &Value) {
        let Some(t) = self.active(generation) else {
            return;
        };
        if let Some(n) = context_of(message) {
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
            let signature = signature(&b.name, &b.input);
            t.tx.emit(EventBody::ToolCall(ToolCall {
                id: b.id,
                name: b.name,
                input: b.input,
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
        if let EventBody::TurnCompleted(done) = &mut body {
            done.context_tokens = self.turn.as_ref().and_then(|t| t.context);
        }
        self.end_turn(body);
    }
}
