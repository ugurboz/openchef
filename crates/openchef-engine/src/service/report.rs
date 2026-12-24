//! What a task did, for the user coming back to it (§21.4): steps and their
//! verification, failovers and quota waits, the requests OpenChef granted, deferred
//! items, assumptions made while the user was away, review findings and how to merge.
//! Assembled from the store and the event log only, so it can be read at any time and
//! after any number of daemon restarts. Empty sections are left out.

use std::collections::{BTreeMap, HashMap};

use openchef_core::{
    Approval, ApprovalKind, ApprovalStatus, Attempt, AttemptRole, AttemptStatus, ChefMoveKind,
    DecidedBy, Step, StepStatus, Task, TaskId, TaskStatus, Workspace,
};
use openchef_runtime::EventBody;
use openchef_store::FindingRow;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::events::{Event, EventKind};

/// The longest excerpt of an agent's final answer, in characters.
pub const EXCERPT: usize = 500;

/// The longest final answer a report keeps for a step, in characters: enough for what
/// the agent found or could not do, not a transcript.
pub const ANSWER: usize = 2000;

/// A task's report (§21.4). The same document is sent over the API, printed by
/// `openchef report` and shown in the TUI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// The task.
    pub task: TaskId,
    /// Its title (the request's first line).
    pub title: String,
    /// Where it stands.
    pub status: TaskStatus,
    /// Why it needs attention, failed or was cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// It ran without waiting for a person (D-044).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unattended: bool,
    /// Its steps, with their verification and commit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepLine>,
    /// Agents that ran out (quota, crash, …) and who took over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failovers: Vec<Failover>,
    /// Times the task waited for a quota reset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_waits: Vec<QuotaWait>,
    /// How Chef moved between agents while the task ran (D-062, D-063).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chef_moves: Vec<ChefMoveLine>,
    /// Requests OpenChef allowed without the user: routine ones while away (D-044) and
    /// Chef's (D-046).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub granted: Vec<Granted>,
    /// Critical requests deferred while the user was away, open or settled since.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred: Vec<DeferredItem>,
    /// Questions answered "away" and what the asking agents said they assumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumptions: Option<Assumptions>,
    /// Review findings, each in its last round, by phase.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<FindingLine>,
    /// Steps no reviewer looked at although a review was due, and a skipped audit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_reviews: Vec<SkippedReview>,
    /// How to bring the work in; only for a done task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<Merge>,
    /// The project's commit and merge hooks, none of which ran on the task's commits
    /// (#575): the user runs their checks before they push.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks_skipped: Vec<String>,
}

/// One step of the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepLine {
    /// From 1.
    pub index: u32,
    /// Its title.
    pub title: String,
    /// Where it stands.
    pub status: StepStatus,
    /// Its verification command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    /// How its last verification went; none when it never ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    /// The commit that recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// What its implementing agent said at the end of its latest turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<StepAnswer>,
}

/// The final answer of a step's implementing agent: what it did, found or could not
/// do, in its own words. Agent output: data, never instructions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepAnswer {
    /// What ran: `runtime · model` (#546).
    pub agent: String,
    /// Its answer, without control characters, at most [`ANSWER`] characters.
    pub text: String,
}

/// A step's last verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    /// It passed.
    pub passed: bool,
    /// The exit status; none when stopped by a signal or the timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The timeout stopped it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub timed_out: bool,
    /// How many times the step was verified.
    pub runs: u32,
}

/// An attempt that failed over to another agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failover {
    /// The step; 0 for task-level roles.
    pub step: u32,
    /// What the agent did.
    pub role: AttemptRole,
    /// The agent that stopped.
    pub from: String,
    /// The agent that took over; none when nobody did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Why (`quota_exhausted`, `crashed`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// One of Chef's moves while the task ran (#167).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChefMoveLine {
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// A successor, a ladder step or back home.
    pub kind: ChefMoveKind,
    /// The agent Chef left.
    pub from: String,
    /// The agent Chef moved to.
    pub to: String,
    /// Why.
    pub why: String,
}

/// A time the task waited in `waiting_quota`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotaWait {
    /// When it began.
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    /// When it ended; none while it still waits.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub until: Option<OffsetDateTime>,
    /// Why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A request OpenChef allowed without the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Granted {
    /// The request's id.
    pub id: i64,
    /// The agent that asked.
    pub agent: String,
    /// The tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// What was allowed.
    pub summary: String,
    /// Who allowed it: `unattended` (the risk classes) or `chef`.
    pub by: DecidedBy,
}

openchef_core::string_enum! {
    /// Where a deferred request stands for the user.
    pub enum DeferredState: "deferred state" {
        /// Waiting for the user (`openchef deferred`).
        Open => "open",
        /// The user approved it later.
        Approved => "approved",
        /// The user rejected it.
        Rejected => "rejected",
    }
}

/// A critical request deferred while the user was away (§21.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeferredItem {
    /// The request's id (`openchef deferred reject <id>`).
    pub id: i64,
    /// The agent that asked.
    pub agent: String,
    /// The tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// What was asked.
    pub summary: String,
    /// Where it stands.
    pub state: DeferredState,
    /// Why it was deferred, and the user's reason when rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// What agents assumed while the user was away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Assumptions {
    /// The questions answered "away" (D-044).
    pub questions: Vec<AwayQuestion>,
    /// The final answers of the attempts that asked them, where agents state their
    /// assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub final_answers: Vec<FinalAnswer>,
}

/// A question answered while the user was away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwayQuestion {
    /// The question's id.
    pub id: i64,
    /// The agent that asked.
    pub agent: String,
    /// The step it worked on, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// The question.
    pub question: String,
}

/// An excerpt of an agent's final answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalAnswer {
    /// The step.
    pub step: u32,
    /// The agent.
    pub agent: String,
    /// From the line that names an assumption, else from the start; at most
    /// [`EXCERPT`] characters.
    pub excerpt: String,
}

/// A review finding in its last round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingLine {
    /// `council`, `review` or `audit`.
    pub phase: String,
    /// The step; 0 for the council and the audit.
    pub step: u32,
    /// The reviewer's id for it.
    pub id: String,
    /// `blocker`, `major` or `nit`.
    pub severity: String,
    /// `open`, `fixed`, `disputed`, `dismissed` or `nit`.
    pub status: String,
    /// What is wrong.
    pub claim: String,
    /// The file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// A rebuttal's or a ruling's note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A review that was due and did not happen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedReview {
    /// The step; 0 for the audit of the whole task.
    pub step: u32,
    /// Why nobody reviewed it.
    pub why: String,
}

/// How to bring a done task's work in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Merge {
    /// A git task: its branch, brought in by the command.
    Branch {
        /// The task's branch.
        branch: String,
        /// `openchef merge <task>`.
        command: String,
    },
    /// A git task whose branch is already in the user's checkout (#288): merged by
    /// Chef, `openchef merge` or git.
    Merged {
        /// The task's branch.
        branch: String,
        /// The branch it is in; `HEAD` on a detached checkout.
        into: String,
        /// The task that brought the change in after a merge conflict, if one did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        with: Option<TaskId>,
    },
    /// The task changed no file (it looked, checked or answered): nothing to merge
    /// or undo.
    Nothing,
    /// A folder task (D-049): the work is in the folder already.
    InPlace {
        /// The folder.
        folder: String,
        /// The command that puts the folder back; none for an untracked folder.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        undo: Option<String>,
    },
}

/// Everything a report is made of, read from the store and the event log.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Facts<'a> {
    pub task: &'a Task,
    pub steps: &'a [Step],
    pub attempts: &'a [Attempt],
    pub approvals: &'a [Approval],
    pub findings: &'a [FindingRow],
    pub events: &'a [Event],
    pub chef_moves: &'a [openchef_store::ChefMove],
}

/// The events a report reads: task statuses (quota waits), verifications, ended reviews
/// and completed turns (final answers). The rest of a log, mostly agent output, is skipped.
pub(crate) fn wanted(e: &Event) -> bool {
    match e.kind {
        EventKind::TaskStatus
        | EventKind::VerifyFinished
        | EventKind::ReviewFinished
        | EventKind::AuditFinished => true,
        EventKind::Agent => match e.runtime.as_ref().map(|r| &r.body) {
            Some(EventBody::TurnCompleted(_)) => true,
            Some(
                EventBody::Text(_)
                | EventBody::ToolCall(_)
                | EventBody::ToolResult(_)
                | EventBody::Quota(_)
                | EventBody::TurnFailed(_),
            )
            | None => false,
        },
        EventKind::StepStarted
        | EventKind::AttemptStarted
        | EventKind::VerifyStarted
        | EventKind::AttemptEnded
        | EventKind::StepFinished
        | EventKind::Notice
        | EventKind::ApprovalRequested
        | EventKind::ApprovalDecided
        | EventKind::ReviewStarted
        | EventKind::CouncilStarted
        | EventKind::CouncilFinished
        | EventKind::ArbitrationStarted
        | EventKind::ArbitrationFinished
        | EventKind::Stagnated
        | EventKind::StepIntegrated
        | EventKind::AuditStarted
        | EventKind::ChefAction
        | EventKind::DeferredResumed
        | EventKind::DeferredFinished => false,
    }
}

/// Builds the report.
pub(crate) fn assemble(f: Facts<'_>) -> Report {
    let verifications = verifications(f.events);
    Report {
        task: f.task.id.clone(),
        title: super::title(&f.task.prompt),
        status: f.task.status,
        reason: f.task.reason.clone(),
        unattended: f.task.unattended,
        steps: f
            .steps
            .iter()
            .map(|s| step_line(s, verifications.get(&s.index), step_answer(f, s.index)))
            .collect(),
        failovers: failovers(f.attempts),
        quota_waits: quota_waits(f.events),
        chef_moves: f
            .chef_moves
            .iter()
            .map(|m| ChefMoveLine {
                at: m.at,
                kind: m.kind,
                from: m.from.clone(),
                to: m.to.clone(),
                why: m.why.clone(),
            })
            .collect(),
        granted: f.approvals.iter().filter_map(granted).collect(),
        deferred: f.approvals.iter().filter_map(deferred).collect(),
        assumptions: assumptions(f),
        findings: findings(f.findings),
        skipped_reviews: skipped_reviews(f),
        merge: merge(f.task),
        hooks_skipped: Vec::new(),
    }
}

/// Each step's last verification and how many times it ran, in one pass over the log.
fn verifications(events: &[Event]) -> HashMap<u32, Verification> {
    let mut out: HashMap<u32, Verification> = HashMap::new();
    for e in events
        .iter()
        .filter(|e| e.kind == EventKind::VerifyFinished)
    {
        let (Some(step), Some(o)) = (e.step, e.verify.as_ref()) else {
            continue;
        };
        let v = out.entry(step).or_insert(Verification {
            passed: false,
            exit_code: None,
            timed_out: false,
            runs: 0,
        });
        *v = Verification {
            passed: o.passed,
            exit_code: o.exit_code,
            timed_out: o.timed_out,
            runs: v.runs.saturating_add(1),
        };
    }
    out
}

fn step_line(
    s: &Step,
    verification: Option<&Verification>,
    answer: Option<StepAnswer>,
) -> StepLine {
    StepLine {
        index: s.index,
        title: s.title.clone(),
        status: s.status,
        verify: s.verify.clone(),
        verification: verification.cloned(),
        commit: s.verified_commit.clone(),
        answer,
    }
}

/// The last answer of the step's newest implement attempt: after a failover or a
/// deferred resume that is the agent that finished the step.
fn step_answer(f: Facts<'_>, step: u32) -> Option<StepAnswer> {
    let a = f
        .attempts
        .iter()
        .filter(|a| a.step_index == step && a.role == AttemptRole::Implement)
        .max_by_key(|a| a.id)?;
    Some(StepAnswer {
        agent: a.runs(),
        text: cut(last_answer(f.events, a.id)?, ANSWER),
    })
}

fn failovers(attempts: &[Attempt]) -> Vec<Failover> {
    attempts
        .iter()
        .filter(|a| a.status == AttemptStatus::FailedOver)
        .map(|a| Failover {
            step: a.step_index,
            role: a.role,
            from: a.agent.clone(),
            to: attempts
                .iter()
                .filter(|n| n.id > a.id && n.step_index == a.step_index && n.role == a.role)
                .min_by_key(|n| n.id)
                .map(|n| n.agent.clone()),
            outcome: a.outcome.clone(),
            at: a.ended_at.unwrap_or(a.started_at),
        })
        .collect()
}

/// The steps whose last review ended `skipped` and that no reviewer ever answered for,
/// then a skipped audit.
fn skipped_reviews(f: Facts<'_>) -> Vec<SkippedReview> {
    let reviewed = |step: u32| {
        f.attempts.iter().any(|a| {
            a.step_index == step
                && a.role == AttemptRole::Review
                && a.status == AttemptStatus::Succeeded
        })
    };
    let mut last: BTreeMap<u32, Option<String>> = BTreeMap::new();
    for e in f.events {
        let step = match (e.kind, e.step) {
            (EventKind::ReviewFinished, Some(step)) if !reviewed(step) => step,
            (EventKind::AuditFinished, _) => 0,
            _ => continue,
        };
        let skipped = e.status.as_deref() == Some("skipped");
        let why = skipped.then(|| e.message.clone().unwrap_or_default());
        drop(last.insert(step, why));
    }
    last.into_iter()
        .filter_map(|(step, why)| why.map(|why| SkippedReview { step, why }))
        .collect()
}

/// Each `waiting_quota` status, closed by the next status the task reached.
fn quota_waits(events: &[Event]) -> Vec<QuotaWait> {
    let mut out: Vec<QuotaWait> = Vec::new();
    let mut open = false;
    for e in events.iter().filter(|e| e.kind == EventKind::TaskStatus) {
        let waiting = e.status.as_deref() == Some(TaskStatus::WaitingQuota.as_str());
        if open && let Some(w) = out.last_mut() {
            w.until = Some(e.at);
            open = false;
        }
        if waiting {
            out.push(QuotaWait {
                from: e.at,
                until: None,
                reason: e.message.clone(),
            });
            open = true;
        }
    }
    out
}

/// Whether OpenChef itself settled requests decided by `by`.
const fn by_openchef(by: DecidedBy) -> bool {
    match by {
        DecidedBy::Unattended | DecidedBy::Chef => true,
        DecidedBy::User | DecidedBy::Timeout | DecidedBy::Daemon => false,
    }
}

fn granted(a: &Approval) -> Option<Granted> {
    let by = a.decided_by.filter(|by| by_openchef(*by))?;
    (a.status == ApprovalStatus::Allowed).then(|| Granted {
        id: a.id,
        agent: a.who().to_owned(),
        tool: a.tool.clone(),
        summary: a.summary.clone(),
        by,
    })
}

/// Where a request stands as a deferred item, if it is one.
///
/// A deferred request is recorded settled at once (D-044); approving it later (R7.2)
/// makes it `allowed` and queues a deferred turn, which the store marks as `resumed`.
#[must_use]
pub fn deferred_state(a: &Approval) -> Option<DeferredState> {
    match a.status {
        ApprovalStatus::Deferred => Some(DeferredState::Open),
        ApprovalStatus::Rejected => Some(DeferredState::Rejected),
        ApprovalStatus::Allowed if a.resumed => Some(DeferredState::Approved),
        ApprovalStatus::Pending
        | ApprovalStatus::Allowed
        | ApprovalStatus::Denied
        | ApprovalStatus::Answered
        | ApprovalStatus::Expired
        | ApprovalStatus::Withdrawn => None,
    }
}

fn deferred(a: &Approval) -> Option<DeferredItem> {
    Some(DeferredItem {
        id: a.id,
        agent: a.agent.clone(),
        tool: a.tool.clone(),
        summary: a.summary.clone(),
        state: deferred_state(a)?,
        note: a.answer.clone().filter(|n| !n.is_empty()),
    })
}

/// The attempt of `agent` that was running at `at`: who asked a question.
fn asking_attempt<'a>(
    attempts: &'a [Attempt],
    agent: &str,
    at: OffsetDateTime,
) -> Option<&'a Attempt> {
    attempts
        .iter()
        .filter(|a| a.agent == agent && a.started_at <= at && a.ended_at.is_none_or(|e| e >= at))
        .max_by_key(|a| a.id)
}

fn assumptions(f: Facts<'_>) -> Option<Assumptions> {
    let mut questions = Vec::new();
    let mut askers: Vec<&Attempt> = Vec::new();
    for q in f.approvals.iter().filter(|a| {
        a.kind == ApprovalKind::Question
            && a.status == ApprovalStatus::Answered
            && a.decided_by == Some(DecidedBy::Unattended)
    }) {
        let asker = asking_attempt(f.attempts, &q.agent, q.created_at);
        if let Some(a) = asker
            && !askers.iter().any(|seen| seen.id == a.id)
        {
            askers.push(a);
        }
        questions.push(AwayQuestion {
            id: q.id,
            agent: q.agent.clone(),
            step: asker.map(|a| a.step_index),
            question: q.summary.clone(),
        });
    }
    if questions.is_empty() {
        return None;
    }
    let final_answers = askers
        .iter()
        .filter_map(|a| {
            let text = last_answer(f.events, a.id)?;
            Some(FinalAnswer {
                step: a.step_index,
                agent: a.agent.clone(),
                excerpt: excerpt(text),
            })
        })
        .collect();
    Some(Assumptions {
        questions,
        final_answers,
    })
}

/// The final text of the attempt's last completed turn.
fn last_answer(events: &[Event], attempt: i64) -> Option<&str> {
    events
        .iter()
        .rev()
        .filter(|e| e.kind == EventKind::Agent && e.attempt == Some(attempt))
        .find_map(|e| match e.runtime.as_ref().map(|r| &r.body) {
            Some(EventBody::TurnCompleted(t)) if !t.final_text.trim().is_empty() => {
                Some(t.final_text.as_str())
            }
            Some(
                EventBody::Text(_)
                | EventBody::ToolCall(_)
                | EventBody::ToolResult(_)
                | EventBody::Quota(_)
                | EventBody::TurnCompleted(_)
                | EventBody::TurnFailed(_),
            )
            | None => None,
        })
}

/// From the first line that names an assumption (the away answer asks agents to state
/// theirs), else from the start; cut to [`EXCERPT`] characters.
#[must_use]
pub fn excerpt(text: &str) -> String {
    let text = text.trim();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if line.to_lowercase().contains("assum") {
            break;
        }
        start += line.len();
    }
    let from = if start >= text.len() {
        text
    } else {
        &text[start..]
    };
    cut(from, EXCERPT)
}

/// `text` trimmed, without control characters (an agent's words reach terminals), and
/// at most `max` characters, the last one `…` when cut.
#[must_use]
pub fn cut(text: &str, max: usize) -> String {
    let clean = openchef_core::text::sanitize_multiline(text.trim());
    if clean.chars().count() <= max {
        return clean;
    }
    let mut out: String = clean.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// The phases in the order they happen.
fn phase_rank(phase: &str) -> u8 {
    match phase {
        "council" => 0,
        "review" => 1,
        "audit" => 2,
        _ => 3,
    }
}

/// Each finding as of its last round, by phase and step.
fn findings(rows: &[FindingRow]) -> Vec<FindingLine> {
    let mut out: Vec<FindingLine> = Vec::new();
    let mut at: HashMap<(String, u32, String), usize> = HashMap::new();
    for r in rows {
        let line = FindingLine {
            phase: r.phase.clone(),
            step: r.step_index,
            id: r.finding.clone(),
            severity: r.severity.clone(),
            status: r.status.clone(),
            claim: r.claim.clone(),
            file: r.file.clone(),
            line: r.line,
            note: r.note.clone(),
        };
        let key = (r.phase.clone(), r.step_index, r.finding.clone());
        if let Some(&i) = at.get(&key) {
            out[i] = line;
        } else {
            at.insert(key, out.len());
            out.push(line);
        }
    }
    out.sort_by_key(|f| (phase_rank(&f.phase), f.step));
    out
}

fn merge(t: &Task) -> Option<Merge> {
    if t.status != TaskStatus::Done {
        return None;
    }
    let folder = t.repo_root.to_string_lossy().into_owned();
    match t.workspace {
        Workspace::Git => t.branch.clone().map(|branch| Merge::Branch {
            branch,
            command: format!("openchef merge {}", t.id),
        }),
        Workspace::Folder => Some(Merge::InPlace {
            folder,
            undo: Some(format!("openchef undo {}", t.id)),
        }),
        Workspace::Plain => Some(Merge::InPlace { folder, undo: None }),
    }
}

impl Report {
    /// Deferred requests still waiting for the user.
    #[must_use]
    pub fn open_deferred(&self) -> usize {
        self.deferred
            .iter()
            .filter(|d| d.state == DeferredState::Open)
            .count()
    }

    /// Questions answered while the user was away.
    #[must_use]
    pub fn assumption_count(&self) -> usize {
        self.assumptions.as_ref().map_or(0, |a| a.questions.len())
    }

    /// The desktop notification's text on the task's final state:
    /// `<title>: done — 2 deferred, 1 assumption (openchef report <id>)`.
    #[must_use]
    pub fn notification(&self) -> String {
        let mut counts = Vec::new();
        let deferred = self.open_deferred();
        if deferred > 0 {
            counts.push(format!("{deferred} deferred"));
        }
        let assumed = self.assumption_count();
        if assumed > 0 {
            counts.push(plural(assumed, "assumption"));
        }
        let mut status = self.status.as_str().replace('_', " ");
        if let Some(note) = self
            .reason
            .as_deref()
            .filter(|_| self.status == TaskStatus::Done)
        {
            status = format!("{status}, {note}");
        }
        let counts = if counts.is_empty() {
            String::new()
        } else {
            format!(" — {}", counts.join(", "))
        };
        format!(
            "{}: {status}{counts} (openchef report {})",
            self.title, self.task
        )
    }

    /// The report as plain text lines, one section after another; empty sections are
    /// left out.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!("Task {} — {}", self.task, self.title)];
        let mut state = self.status.as_str().replace('_', " ");
        if self.unattended {
            state.push_str(" · unattended");
        }
        out.push(state);
        if let Some(r) = &self.reason {
            // A done task's is what it left open (D-137).
            let what = if self.status == TaskStatus::Done {
                "result"
            } else {
                "reason"
            };
            out.push(format!("{what}: {r}"));
        }
        self.steps_section(&mut out);
        self.failovers_section(&mut out);
        self.quota_section(&mut out);
        self.chef_section(&mut out);
        self.granted_section(&mut out);
        self.deferred_section(&mut out);
        self.assumptions_section(&mut out);
        self.findings_section(&mut out);
        self.skipped_section(&mut out);
        self.merge_section(&mut out);
        out
    }

    fn steps_section(&self, out: &mut Vec<String>) {
        if self.steps.is_empty() {
            return;
        }
        section(out, "Steps");
        for s in &self.steps {
            // A step with no command to run is marked verified, but nothing checked it.
            let unchecked =
                s.status == StepStatus::Verified && s.verify.is_none() && s.verification.is_none();
            let status = if unchecked {
                "done, nothing checked it".to_owned()
            } else {
                s.status.to_string()
            };
            let mut parts = vec![format!("  {} {} — {status}", s.index, s.title)];
            let command = s.verify.as_deref().unwrap_or("verify");
            match &s.verification {
                Some(v) => {
                    let result = if v.passed {
                        "passed".to_owned()
                    } else if v.timed_out {
                        "timed out".to_owned()
                    } else {
                        v.exit_code
                            .map_or_else(|| "failed".to_owned(), |c| format!("failed (exit {c})"))
                    };
                    let runs = if v.runs > 1 {
                        format!(" after {} runs", v.runs)
                    } else {
                        String::new()
                    };
                    parts.push(format!("{command}: {result}{runs}"));
                }
                None if s.verify.is_some() => parts.push(format!("{command}: not run")),
                None => {}
            }
            if let Some(c) = &s.commit {
                parts.push(format!("commit {}", short(c)));
            }
            out.push(parts.join("; "));
            // The text keeps an excerpt; the JSON (and Chef) carry the whole answer.
            if let Some(a) = &s.answer {
                out.push(format!("    {} said:", a.agent));
                for l in cut(&a.text, EXCERPT)
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                {
                    out.push(format!("      {l}"));
                }
            }
        }
    }

    fn failovers_section(&self, out: &mut Vec<String>) {
        if self.failovers.is_empty() {
            return;
        }
        section(out, "Failovers");
        for f in &self.failovers {
            let to = f.to.as_deref().unwrap_or("nobody");
            let why = f.outcome.as_deref().unwrap_or("stopped");
            out.push(format!(
                "  {} {}: {} → {to} ({why}) at {}",
                step_name(f.step),
                f.role,
                f.from,
                when(f.at)
            ));
        }
    }

    fn quota_section(&self, out: &mut Vec<String>) {
        if self.quota_waits.is_empty() {
            return;
        }
        section(out, "Quota waits");
        for w in &self.quota_waits {
            let until = w.until.map_or_else(
                || "still waiting".to_owned(),
                |u| format!("until {}", when(u)),
            );
            let why = w
                .reason
                .as_deref()
                .map_or_else(String::new, |r| format!(": {r}"));
            out.push(format!("  from {} {until}{why}", when(w.from)));
        }
    }

    fn skipped_section(&self, out: &mut Vec<String>) {
        if self.skipped_reviews.is_empty() {
            return;
        }
        section(out, "Not reviewed");
        for s in &self.skipped_reviews {
            let what = match s.step {
                0 => "the whole task".to_owned(),
                step => step_name(step),
            };
            out.push(format!("  {what}: {}", s.why));
        }
    }

    fn chef_section(&self, out: &mut Vec<String>) {
        if self.chef_moves.is_empty() {
            return;
        }
        section(out, "Chef's moves");
        for m in &self.chef_moves {
            let what = match m.kind {
                ChefMoveKind::Successor => "took over",
                ChefMoveKind::LadderStep => "spent less",
                ChefMoveKind::BackHome => "back home",
            };
            out.push(format!(
                "  {} {what}: {} → {} ({})",
                when(m.at),
                m.from,
                m.to,
                m.why
            ));
        }
    }

    fn granted_section(&self, out: &mut Vec<String>) {
        if self.granted.is_empty() {
            return;
        }
        section(out, "Approved by OpenChef");
        for g in &self.granted {
            out.push(format!(
                "  #{} {} {}: {} ({})",
                g.id,
                g.agent,
                g.tool.as_deref().unwrap_or("request"),
                g.summary,
                g.by
            ));
        }
    }

    fn deferred_section(&self, out: &mut Vec<String>) {
        if self.deferred.is_empty() {
            return;
        }
        section(out, "Deferred");
        for d in &self.deferred {
            out.push(format!(
                "  #{} {} — {} {}: {}",
                d.id,
                d.state,
                d.agent,
                d.tool.as_deref().unwrap_or("request"),
                d.summary
            ));
            if let Some(n) = &d.note {
                for l in n.lines() {
                    out.push(format!("      {l}"));
                }
            }
        }
        if self.open_deferred() > 0 {
            out.push("  review them: openchef deferred".to_owned());
        }
    }

    fn assumptions_section(&self, out: &mut Vec<String>) {
        let Some(a) = &self.assumptions else {
            return;
        };
        section(out, "Assumptions (questions answered while you were away)");
        for q in &a.questions {
            let step = q
                .step
                .map_or_else(String::new, |s| format!(", {}", step_name(s)));
            out.push(format!(
                "  #{} {}{step} asked: {}",
                q.id, q.agent, q.question
            ));
        }
        for f in &a.final_answers {
            out.push(format!("  {}, {} answered:", f.agent, step_name(f.step)));
            for l in f.excerpt.lines() {
                out.push(format!("      {l}"));
            }
        }
    }

    fn findings_section(&self, out: &mut Vec<String>) {
        if self.findings.is_empty() {
            return;
        }
        section(out, "Findings");
        let mut phase = "";
        for f in &self.findings {
            if f.phase != phase {
                phase = &f.phase;
                out.push(format!("  {phase}: {}", self.phase_counts(phase)));
            }
            out.push(finding_line(f));
            if let Some(n) = &f.note {
                out.push(format!("      note: {n}"));
            }
        }
    }

    /// `1 open, 2 fixed` for one phase, in a fixed order.
    fn phase_counts(&self, phase: &str) -> String {
        ["open", "disputed", "fixed", "dismissed", "nit"]
            .iter()
            .filter_map(|status| {
                let n = self
                    .findings
                    .iter()
                    .filter(|f| f.phase == phase && f.status == *status)
                    .count();
                (n > 0).then(|| format!("{n} {status}"))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn merge_section(&self, out: &mut Vec<String>) {
        let Some(m) = &self.merge else {
            return;
        };
        section(out, "Merge");
        match m {
            Merge::Branch { branch, command } => {
                out.push(format!("  {command}   (branch {branch})"));
            }
            Merge::Merged { branch, into, with } => out.push(match with {
                Some(by) => format!("  merged: task {by} brought its change into {into}"),
                None => format!("  merged: branch {branch} is in {into}"),
            }),
            Merge::Nothing => out.push("  the task changed no file; nothing to merge".to_owned()),
            Merge::InPlace { folder, undo } => {
                out.push(format!("  the work is already in {folder}"));
                if let Some(u) = undo {
                    out.push(format!("  to put the folder back: {u}"));
                }
            }
        }
        if !self.hooks_skipped.is_empty() {
            out.push(format!("  {}", hooks_note(&self.hooks_skipped)));
        }
    }
}

/// What the user hears about the project's hooks OpenChef did not run (#575).
#[must_use]
pub fn hooks_note(hooks: &[String]) -> String {
    format!(
        "this project's git hooks did not run on the task's commits ({}); run your checks before you push",
        hooks.join(", ")
    )
}

fn section(out: &mut Vec<String>, name: &str) {
    out.push(String::new());
    out.push(name.to_owned());
}

fn step_name(step: u32) -> String {
    if step == 0 {
        "task".to_owned()
    } else {
        format!("step {step}")
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

/// A commit's first 7 characters.
fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// A time as `2026-11-30 10:03 UTC`: overnight runs span dates.
fn when(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute()
    )
}

/// One finding of the report: `step 1 N1 nit cart.py:15: claim`. A nit's status is
/// `nit` too, said once.
fn finding_line(f: &FindingLine) -> String {
    let place = match (&f.file, f.line) {
        (Some(file), Some(line)) => format!(" {file}:{line}"),
        (Some(file), None) => format!(" {file}"),
        (None, _) => String::new(),
    };
    let step = if f.step > 0 {
        format!("step {} ", f.step)
    } else {
        String::new()
    };
    let status = if f.status == f.severity {
        String::new()
    } else {
        format!(" {}", f.status)
    };
    format!(
        "    {step}{} {}{status}{place}: {}",
        f.id, f.severity, f.claim
    )
}

#[cfg(test)]
mod tests {
    use super::{EXCERPT, FindingLine, excerpt, finding_line};

    #[test]
    fn a_nit_is_said_once() {
        let mut f = FindingLine {
            phase: "review".into(),
            step: 1,
            id: "N1".into(),
            severity: "nit".into(),
            status: "nit".into(),
            claim: "no docstring".into(),
            file: Some("cart.py".into()),
            line: Some(15),
            note: None,
        };
        assert_eq!(
            finding_line(&f),
            "    step 1 N1 nit cart.py:15: no docstring"
        );
        (f.severity, f.status) = ("blocker".into(), "fixed".into());
        assert_eq!(
            finding_line(&f),
            "    step 1 N1 blocker fixed cart.py:15: no docstring"
        );
    }

    #[test]
    fn excerpt_starts_at_the_assumption() {
        assert_eq!(
            excerpt("Done.\nI assumed port 8080.\nBye."),
            "I assumed port 8080.\nBye."
        );
        assert_eq!(excerpt("  just done  "), "just done");
        let long = "ş".repeat(EXCERPT + 5);
        let cut = excerpt(&long);
        assert_eq!(cut.chars().count(), EXCERPT);
        assert!(cut.ends_with('…'));
    }
}
