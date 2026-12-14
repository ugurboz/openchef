//! Codex's server requests: approvals, permission decisions and questions for the
//! user.

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{ASK_USER_TOOL, Actor, CODE_INVALID_PARAMS, Internal};
use crate::codex::protocol::{
    CommandApproval, Elicitation, FileChangeApproval, UserInput, v2_decision,
};
use crate::linerpc::{CODE_METHOD_NOT_FOUND, RpcError};
use crate::{ApprovalRequest, Decision, Question, RequestKind};

impl Actor {
    #[allow(clippy::too_many_lines, reason = "one arm per protocol method")]
    pub(super) fn on_request(
        &self,
        method: &str,
        params: &Value,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    ) {
        match method {
            "item/commandExecution/requestApproval" => {
                let Some(p) = parse::<CommandApproval>(params) else {
                    return invalid(reply, method);
                };
                let request = ApprovalRequest {
                    session: self.session.clone(),
                    kind: RequestKind::Command,
                    tool: "Bash".to_owned(),
                    command: Some(p.command),
                    paths: if p.cwd.is_empty() {
                        Vec::new()
                    } else {
                        vec![p.cwd]
                    },
                    description: p.reason.unwrap_or_default(),
                    input: Value::Null,
                    raw: params.clone(),
                };
                self.decide(
                    request,
                    cancel,
                    reply,
                    |d| json!({ "decision": v2_decision(d.allow, d.for_session) }),
                );
            }
            "item/fileChange/requestApproval" => {
                let Some(p) = parse::<FileChangeApproval>(params) else {
                    return invalid(reply, method);
                };
                let mut paths = self.items.get(&p.item_id).cloned().unwrap_or_default();
                paths.extend(p.grant_root.filter(|r| !r.is_empty()));
                let request = ApprovalRequest {
                    session: self.session.clone(),
                    kind: RequestKind::FileChange,
                    tool: "Edit".to_owned(),
                    command: None,
                    paths,
                    description: p.reason.unwrap_or_default(),
                    input: Value::Null,
                    raw: params.clone(),
                };
                self.decide(
                    request,
                    cancel,
                    reply,
                    |d| json!({ "decision": v2_decision(d.allow, d.for_session) }),
                );
            }
            "mcpServer/elicitation/request" => {
                let Some(p) = parse::<Elicitation>(params) else {
                    return invalid(reply, method);
                };
                if p.meta.approval_kind != "mcp_tool_call" {
                    // Free-form elicitations (forms) are not supported; declining lets
                    // the agent continue without the answer.
                    drop(reply.send(Ok(json!({ "action": "decline" }))));
                    return;
                }
                let own = self
                    .spec
                    .ask_user
                    .as_ref()
                    .is_some_and(|m| m.name == p.server_name);
                if own && p.meta.tool_name == ASK_USER_TOOL {
                    drop(reply.send(Ok(json!({ "action": "accept", "content": {} }))));
                    return;
                }
                let request = ApprovalRequest {
                    session: self.session.clone(),
                    kind: RequestKind::Tool,
                    tool: format!("mcp__{}__{}", p.server_name, p.meta.tool_name),
                    command: None,
                    paths: Vec::new(),
                    description: p.message,
                    input: p.meta.tool_params,
                    raw: params.clone(),
                };
                self.decide(request, cancel, reply, |d| {
                    if d.allow {
                        json!({ "action": "accept", "content": {} })
                    } else {
                        json!({ "action": "decline" })
                    }
                });
            }
            "item/tool/requestUserInput" => {
                let Some(p) = parse::<UserInput>(params) else {
                    return invalid(reply, method);
                };
                self.answer_questions(p, cancel, reply);
            }
            "execCommandApproval" | "applyPatchApproval" => {
                // Legacy (v1) approvals, treated like their v2 counterparts.
                let (kind, tool) = if method == "applyPatchApproval" {
                    (RequestKind::FileChange, "Edit")
                } else {
                    (RequestKind::Command, "Bash")
                };
                let request = ApprovalRequest {
                    session: self.session.clone(),
                    kind,
                    tool: tool.to_owned(),
                    command: None,
                    paths: Vec::new(),
                    description: String::new(),
                    input: Value::Null,
                    raw: params.clone(),
                };
                self.decide(request, cancel, reply, |d| {
                    let decision = match (d.allow, d.for_session) {
                        (true, true) => "approved_for_session",
                        (true, false) => "approved",
                        (false, _) => "denied",
                    };
                    json!({ "decision": decision })
                });
            }
            "account/chatgptAuthTokens/refresh" => {
                drop(reply.send(Err(RpcError::server(
                    "OpenChef does not manage Codex credentials; run `codex login`",
                ))));
            }
            other => {
                drop(reply.send(Err(RpcError {
                    code: CODE_METHOD_NOT_FOUND,
                    message: format!("OpenChef does not handle {other}"),
                    data: None,
                })));
            }
        }
    }

    /// Asks the approver on its own task. Failing to decide denies: an undecided request
    /// must never run. A denial is counted on the turn it happened in.
    pub(super) fn decide(
        &self,
        request: ApprovalRequest,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<Value, RpcError>>,
        answer: fn(&Decision) -> Value,
    ) {
        let approver = Arc::clone(&self.spec.approver);
        let (internal, turn) = (self.internal_tx.clone(), self.turn.as_ref().map(|t| t.id));
        drop(tokio::spawn(async move {
            let decision = approver.approve(request, cancel).await.unwrap_or_else(|e| {
                Decision::deny(format!("OpenChef could not decide this request: {e}"))
            });
            if !decision.allow
                && let Some(turn) = turn
            {
                drop(internal.send(Internal::Denied { turn }));
            }
            drop(reply.send(Ok(answer(&decision))));
        }));
    }

    pub(super) fn answer_questions(
        &self,
        input: UserInput,
        cancel: CancellationToken,
        reply: oneshot::Sender<Result<Value, RpcError>>,
    ) {
        let approver = Arc::clone(&self.spec.approver);
        let session = self.session.clone();
        drop(tokio::spawn(async move {
            let mut answers = Map::new();
            for q in input.questions {
                let options = q
                    .options
                    .unwrap_or_default()
                    .into_iter()
                    .map(|o| o.label)
                    .collect();
                let question = Question {
                    session: session.clone(),
                    text: q.question,
                    options,
                };
                match approver.answer(question, cancel.clone()).await {
                    Ok(a) => drop(answers.insert(q.id, json!({ "answers": [a] }))),
                    Err(e) => {
                        drop(reply.send(Err(RpcError::server(format!("answer question: {e}")))));
                        return;
                    }
                }
            }
            drop(reply.send(Ok(json!({ "answers": answers }))));
        }));
    }
}

pub(super) fn parse<T: DeserializeOwned>(params: &Value) -> Option<T> {
    serde_json::from_value(params.clone()).ok()
}

pub(super) fn invalid(reply: oneshot::Sender<Result<Value, RpcError>>, method: &str) {
    drop(reply.send(Err(RpcError {
        code: CODE_INVALID_PARAMS,
        message: format!("invalid {method} params"),
        data: None,
    })));
}
