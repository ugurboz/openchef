//! The approval queue API (§9.2), ported from Go `internal/daemon/approvals.go`.

use std::collections::HashMap;
use std::sync::Arc;

use openchef_api::{
    ApprovalListParams, ApproveDeferredParams, AskParams, AskResult, CODE_INVALID_PARAMS,
    CODE_TASK_INVALID, DecideParams, METHOD_APPROVAL_APPROVE_DEFERRED, METHOD_APPROVAL_ASK,
    METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_APPROVAL_REJECT, RejectDeferredParams,
    Verdict, rpc_error,
};
use openchef_core::{ApprovalKind, ApprovalStatus, AttemptStatus, DecidedBy, Decision};
use openchef_engine::service::{AskRequest, Error as ServiceError, Service};
use openchef_runtime::linerpc::RpcError;
use openchef_store::ApprovalFilter;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::Method;
use crate::approver::{AWAY, log_unrecorded};
use crate::tasks::{decode, decode_required, encode, rpc_err, task_id};

/// The approval methods, served by `service`.
#[must_use]
pub fn approval_methods(service: Service) -> HashMap<String, Method> {
    let service = Arc::new(service);
    let mut methods: HashMap<String, Method> = HashMap::new();
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_LIST.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { list(&s, params).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_DECIDE.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { decide(&s, params).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_REJECT.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { reject(&s, params).await })
        }),
    );
    let s = Arc::clone(&service);
    methods.insert(
        METHOD_APPROVAL_APPROVE_DEFERRED.into(),
        Arc::new(move |_conn, params, _cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { approve_deferred(&s, params).await })
        }),
    );
    let s = service;
    methods.insert(
        METHOD_APPROVAL_ASK.into(),
        Arc::new(move |_conn, params, cancel| {
            let s = Arc::clone(&s);
            Box::pin(async move { ask(&s, params, cancel).await })
        }),
    );
    methods
}

async fn list(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: ApprovalListParams = decode(params)?;
    let filter = ApprovalFilter {
        task: p.task.as_deref().map(task_id).transpose()?,
        // Deferred ones are settled for the agent, so they need `all` off on their own.
        pending: !p.all && !p.deferred,
        deferred: p.deferred,
        limit: p.limit,
    };
    encode(&s.approvals(filter).await.map_err(|e| rpc_err(&e))?)
}

async fn reject(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: RejectDeferredParams = decode_required(params)?;
    let reason = p.reason.filter(|r| !r.trim().is_empty());
    match s.reject_deferred(p.id, reason).await {
        Ok(a) => encode(&a),
        Err(ServiceError::Store(e)) if e.is_not_found() => Err(rpc_error(
            CODE_TASK_INVALID,
            format!("no such request {}", p.id),
        )),
        Err(e) => Err(rpc_err(&e)),
    }
}

async fn approve_deferred(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: ApproveDeferredParams = decode_required(params)?;
    match s.approve_deferred(p.id).await {
        Ok(a) => encode(&a),
        Err(ServiceError::Store(e)) if e.is_not_found() => Err(rpc_error(
            CODE_TASK_INVALID,
            format!("no such request {}", p.id),
        )),
        Err(e) => Err(rpc_err(&e)),
    }
}

async fn decide(s: &Service, params: Value) -> Result<Value, RpcError> {
    let p: DecideParams = decode_required(params)?;
    let status = match p.verdict {
        Verdict::Allow => ApprovalStatus::Allowed,
        Verdict::Deny => ApprovalStatus::Denied,
        Verdict::Answer => ApprovalStatus::Answered,
    };
    let text = p.text.filter(|t| !t.is_empty());
    match s.decide(p.id, status, text).await {
        Ok(a) => encode(&a),
        // Users settle "requests" (`openchef approve 12`), whatever the store calls them.
        Err(ServiceError::Store(e)) if e.is_not_found() => Err(rpc_error(
            CODE_TASK_INVALID,
            format!("no such request {}", p.id),
        )),
        Err(e) => Err(rpc_err(&e)),
    }
}

/// Whether the user is away for this question (D-044): the task is unattended and the
/// asking agent's running attempt works after plan approval. The decision rests on the
/// daemon's own records, not on anything the asking process says.
async fn away(s: &Service, req: &AskRequest) -> Result<bool, ServiceError> {
    let detail = s.get(&req.task).await?;
    if !detail.task.unattended {
        return Ok(false);
    }
    Ok(detail
        .attempts
        .iter()
        .rev()
        .find(|a| a.agent == req.agent && a.status == AttemptStatus::Running)
        .is_some_and(|a| crate::approver::after_plan(a.role)))
}

/// Answers at once with the away answer and records it; a failed record never blocks
/// the agent, as for questions asked through the runtime ([`crate::approver`]).
async fn answer_away(s: &Service, req: AskRequest) -> Result<Value, RpcError> {
    let recorded = s
        .record(
            req,
            Decision {
                status: ApprovalStatus::Answered,
                answer: Some(AWAY.to_owned()),
                decided_by: DecidedBy::Unattended,
            },
        )
        .await;
    if let Err(e) = recorded {
        log_unrecorded(&e);
    }
    encode(&AskResult {
        status: ApprovalStatus::Answered.to_string(),
        answer: Some(AWAY.to_owned()),
    })
}

/// Waits for the answer; the client going away withdraws the question.
async fn ask(s: &Service, params: Value, cancel: CancellationToken) -> Result<Value, RpcError> {
    let p: AskParams = decode_required(params)?;
    if p.agent.is_empty() || p.question.is_empty() {
        return Err(rpc_error(
            CODE_INVALID_PARAMS,
            "agent and question are required",
        ));
    }
    let req = AskRequest {
        task: task_id(&p.task)?,
        agent: p.agent,
        kind: ApprovalKind::Question,
        tool: None,
        summary: p.question,
        options: p.options,
        raw: None,
        chef: false,
    };
    if away(s, &req).await.map_err(|e| rpc_err(&e))? {
        return answer_away(s, req).await;
    }
    let a = s.ask(req, &cancel).await.map_err(|e| rpc_err(&e))?;
    let answered = a.status == ApprovalStatus::Answered;
    encode(&AskResult {
        status: a.status.to_string(),
        answer: a.answer.filter(|_| answered),
    })
}

/// The whole service API: tasks and approvals.
#[must_use]
pub fn service_methods(service: Service) -> HashMap<String, Method> {
    let mut methods = crate::task_methods(service.clone());
    methods.extend(approval_methods(service));
    methods
}
