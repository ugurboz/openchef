//! What a finished task taught about its project (#334): the checks that passed, what
//! failed before it did and what reviewers had fixed. Only facts the store holds, never
//! an agent's output.

use openchef_core::text::first_line;
use openchef_core::{Attempt, AttemptRole, AttemptStatus, Step, StepStatus, Task, TaskStatus};
use openchef_store::{Error, FindingRow, Store};

/// The most characters of a goal, a title or a finding.
const PHRASE: usize = 100;
/// The most characters of a check: it is worth more whole.
const CHECK: usize = 200;

/// The lesson of `task`, or `None` when it taught nothing: it was cancelled, it goes on,
/// or no step got anywhere.
pub(super) async fn of(store: &Store, task: &Task) -> Result<Option<String>, Error> {
    match task.status {
        TaskStatus::Done | TaskStatus::Failed => {}
        TaskStatus::Planning
        | TaskStatus::AwaitingApproval
        | TaskStatus::Running
        | TaskStatus::Reviewing
        | TaskStatus::WaitingQuota
        | TaskStatus::NeedsAttention
        | TaskStatus::Cancelled => return Ok(None),
    }
    let steps = store.steps(&task.id).await?;
    let attempts = store.attempts(&task.id).await?;
    let findings = store.findings(&task.id).await?;
    Ok(text(task, &steps, &attempts, &findings))
}

fn text(
    task: &Task,
    steps: &[Step],
    attempts: &[Attempt],
    findings: &[FindingRow],
) -> Option<String> {
    let mut lines = Vec::new();
    let mut checks: Vec<String> = Vec::new();
    for s in steps.iter().filter(|s| s.status == StepStatus::Verified) {
        let check = format!("`{}`", first_line(s.verify.as_deref()?, CHECK));
        if check != "``" && !checks.contains(&check) {
            checks.push(check);
        }
    }
    if !checks.is_empty() {
        lines.push(format!("Checks that passed: {}.", checks.join(", ")));
    }
    let failed: Vec<String> = steps
        .iter()
        .filter_map(|s| {
            let times = attempts
                .iter()
                .filter(|a| {
                    a.step_index == s.index
                        && a.role == AttemptRole::Implement
                        && a.status == AttemptStatus::Failed
                })
                .count();
            (times > 0).then(|| format!("{} ({times}×)", first_line(&s.title, PHRASE)))
        })
        .collect();
    if !failed.is_empty() {
        lines.push(format!("Failed attempts: {}.", failed.join("; ")));
    }
    let fixed: Vec<String> = findings
        .iter()
        .filter(|f| f.status == "fixed")
        .map(|f| first_line(&f.claim, PHRASE))
        .collect();
    if !fixed.is_empty() {
        lines.push(format!("Reviewers had this fixed: {}.", fixed.join("; ")));
    }
    if lines.is_empty() {
        return None;
    }
    let goal = first_line(&task.prompt, PHRASE);
    lines.insert(0, format!("{goal}: {}.", task.status));
    Some(lines.join("\n"))
}
