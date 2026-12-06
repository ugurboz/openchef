//! Approval queue methods (§9.2), ported from Go `api/approvals.go`. Requests reach
//! viewers as task events (`approval_requested`, `approval_decided`).

use openchef_core::Approval;
use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Lists queued requests.
pub const METHOD_APPROVAL_LIST: &str = "approval/list";
/// Settles a request.
pub const METHOD_APPROVAL_DECIDE: &str = "approval/decide";
/// Queues an agent's question and waits for the answer (the `ask_user` MCP server).
pub const METHOD_APPROVAL_ASK: &str = "approval/ask";
/// Rejects a request deferred while the user was away (D-044).
pub const METHOD_APPROVAL_REJECT: &str = "approval/reject";
/// Approves a request deferred while the user was away: its task finishes it (R7.2).
pub const METHOD_APPROVAL_APPROVE_DEFERRED: &str = "approval/approve_deferred";
/// Says the connection shows a folder's requests to the user until it closes: what
/// Chef allows there is held for them to stop (D-068).
pub const METHOD_APPROVAL_WATCH: &str = "approval/watch";

/// A request was already settled; the message says how.
pub const CODE_APPROVAL_SETTLED: i64 = -32011;

/// `approval/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalListParams {
    /// Only this task's requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Include settled requests; by default only pending ones.
    #[serde(default)]
    pub all: bool,
    /// Only requests deferred while the user was away (D-044).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
    /// At most the newest this many.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// How a person settles a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Allow a permission request.
    Allow,
    /// Deny a permission request.
    Deny,
    /// Answer a question.
    Answer,
}

/// What an allowed request leaves behind, as Claude Code's "don't ask again" (D-056).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Remember {
    /// Requests like this one run without asking in this project: the request's rules
    /// go to the project's `.openchef/settings.local.toml`.
    Project,
    /// Nothing asks again, anywhere: every tool is allowed in the user's settings.
    /// Deny rules, the user's ask rules and OpenChef's invariants still apply.
    Everything,
}

/// `approval/decide`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecideParams {
    /// The request.
    pub id: i64,
    /// The verdict.
    pub verdict: Verdict,
    /// The answer to a question, or the message a denied agent sees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// With [`Verdict::Allow`]: what to remember so it is not asked again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<Remember>,
}

/// `approval/ask`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskParams {
    /// The task asking.
    pub task: String,
    /// The agent asking.
    pub agent: String,
    /// The question.
    pub question: String,
    /// Suggested answers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

/// `approval/watch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalWatchParams {
    /// Any directory inside the folder or repository shown.
    pub dir: String,
}

/// `approval/reject`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectDeferredParams {
    /// The deferred request.
    pub id: i64,
    /// Why, kept for the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `approval/approve_deferred`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveDeferredParams {
    /// The deferred request.
    pub id: i64,
}

/// How a question was settled; `answer` is set only when it was answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskResult {
    /// The approval status.
    pub status: String,
    /// The answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

impl Client {
    /// Queued requests, oldest first.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn approvals(&self, p: &ApprovalListParams) -> Result<Vec<Approval>, Error> {
        self.call(METHOD_APPROVAL_LIST, p).await
    }

    /// Settles a request.
    ///
    /// # Errors
    ///
    /// When the call fails; a late decision carries [`CODE_APPROVAL_SETTLED`].
    pub async fn decide(&self, p: &DecideParams) -> Result<Approval, Error> {
        self.call(METHOD_APPROVAL_DECIDE, p).await
    }

    /// Rejects a deferred request.
    ///
    /// # Errors
    ///
    /// When the call fails; a request that is not deferred carries
    /// [`CODE_APPROVAL_SETTLED`].
    pub async fn reject_deferred(&self, p: &RejectDeferredParams) -> Result<Approval, Error> {
        self.call(METHOD_APPROVAL_REJECT, p).await
    }

    /// Approves a deferred request: its task runs a deferred turn that finishes it.
    ///
    /// # Errors
    ///
    /// When the call fails; a request that is not deferred carries
    /// [`CODE_APPROVAL_SETTLED`], a task that has not stopped [`crate::CODE_TASK_INVALID`].
    pub async fn approve_deferred(&self, p: &ApproveDeferredParams) -> Result<Approval, Error> {
        self.call(METHOD_APPROVAL_APPROVE_DEFERRED, p).await
    }

    /// Tells the daemon this connection shows `dir`'s requests to the user (D-068).
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn approval_watch(&self, p: &ApprovalWatchParams) -> Result<(), Error> {
        let _ack: serde_json::Value = self.call(METHOD_APPROVAL_WATCH, p).await?;
        Ok(())
    }

    /// Puts a question to the user and waits.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn ask(&self, p: &AskParams) -> Result<AskResult, Error> {
        self.call(METHOD_APPROVAL_ASK, p).await
    }
}
