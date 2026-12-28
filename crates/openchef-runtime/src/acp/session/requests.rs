//! The agent's permission requests and OpenChef's answers.

use std::sync::Arc;

use openchef_core::PermissionMode;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{Actor, CODE_INVALID_PARAMS, Internal};
use crate::Decision;
use crate::acp::protocol::{PermissionParams, cancelled, selected};
use crate::cursor::cli;
use crate::linerpc::RpcError;
use crate::rawlog::{Dir, RawLog};

impl Actor {
    pub(crate) fn on_permission(
        &mut self,
        generation: u64,
        raw: &Value,
        peer_closed: &CancellationToken,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    ) {
        let mut p: PermissionParams = match serde_json::from_value(raw.clone()) {
            Ok(p) => p,
            Err(e) => {
                drop(reply.send(Err(RpcError {
                    code: CODE_INVALID_PARAMS,
                    message: format!("invalid params: {e}"),
                    data: None,
                })));
                return;
            }
        };
        if self.cli.is_cursor_cli() {
            if p.offers(cli::SKIP_QUESTION) {
                // The CLI's own question: its agent has OpenChef's `ask_user` instead.
                drop(reply.send(Ok(selected(cli::SKIP_QUESTION))));
                return;
            }
            // The request repeats only the call's title; its input came before, if at all.
            let call = &mut p.tool_call;
            let known = self
                .turn
                .as_ref()
                .and_then(|t| t.calls.get(&call.tool_call_id));
            if let Some(mut whole) = known.cloned() {
                cli::merge(&mut whole, std::mem::take(call));
                *call = whole;
            }
            cli::describe(call);
        }
        let mut request = p.approval_request(self.session.clone(), raw, self.ask_user_name());
        if cfg!(windows) {
            request.command = request.command.map(|c| self.cli.shell().command(&c));
        }
        let own_question = self
            .ask_user_name()
            .is_some_and(|n| request.tool == format!("mcp__{n}__ask_user"));
        // Confined, no request is a sandbox escape: every command asks (`write_settings`),
        // so the approver decides, and in plan mode it lets only reads run (D-056).
        let plan = self.spec.mode == PermissionMode::Plan && self.spec.confine.is_none();
        let approver = Arc::clone(&self.spec.approver);
        let log = self.log.clone();
        let Some(t) = self.active(generation) else {
            drop(reply.send(Ok(answer(
                &p,
                &Decision::deny("no OpenChef turn is active"),
                &log,
            ))));
            return;
        };
        if own_question {
            drop(reply.send(Ok(answer(&p, &Decision::allow(), &log)))); // OpenChef's own question tool
            return;
        }
        if plan {
            // D-015: plan is read-only; only sandboxed reads run, every request is refused.
            t.denials += 1;
            let d = Decision::deny(
                "plan mode is read-only: OpenChef refuses edits and commands outside the sandbox",
            );
            t.refused = Some(d.message.clone());
            drop(
                t.refused_calls
                    .insert(p.tool_call.tool_call_id.clone(), d.message.clone()),
            );
            drop(reply.send(Ok(answer(&p, &d, &log))));
            return;
        }
        let (turn, perms, internal) = (t.id, t.perms.clone(), self.internal_tx.clone());
        let ask = CancellationToken::new();
        let watcher = {
            let (ask, perms, closed) = (ask.clone(), perms.clone(), peer_closed.clone());
            async move {
                tokio::select! {
                    () = perms.cancelled() => ask.cancel(),
                    () = closed.cancelled() => ask.cancel(),
                    () = ask.cancelled() => {}
                }
            }
        };
        drop(tokio::spawn(async move {
            let watching = tokio::spawn(watcher);
            let decided = approver.approve(request, ask.clone()).await;
            let interrupted = ask.is_cancelled() && perms.is_cancelled();
            ask.cancel();
            let _watched = watching.await; // ends as soon as `ask` is cancelled
            if interrupted {
                drop(reply.send(Ok(cancelled())));
                return;
            }
            let d = decided.unwrap_or_else(|e| {
                Decision::deny(format!("OpenChef could not decide this request: {e}"))
            });
            if !d.allow {
                drop(internal.send(Internal::Denied {
                    turn,
                    call: p.tool_call.tool_call_id.clone(),
                    message: d.message.clone(),
                }));
            }
            drop(reply.send(Ok(answer(&p, &d, &log))));
        }));
    }
}

/// The reply to a permission request for decision `d` (D-016: options by kind).
pub(super) fn answer(p: &PermissionParams, d: &Decision, log: &RawLog) -> Value {
    let kind = if d.allow { "allow_once" } else { "reject_once" };
    if let Some(id) = p.option_id(kind) {
        return selected(id);
    }
    log.note(
        Dir::Note,
        &format!("no {kind} option; cancelling the request"),
    );
    cancelled()
}
