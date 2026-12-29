//! What a finished task taught about its project (#334): the checks that passed, what
//! failed before it did and what reviewers had fixed. The findings are the only words of
//! an agent in it.

use openchef_core::text::first_line;
use openchef_core::{Attempt, AttemptRole, AttemptStatus, Step, StepStatus, Task, TaskStatus};
use openchef_store::{Error, FindingRow, Store};

/// The most characters of a goal, a title or a finding.
const PHRASE: usize = 100;
/// The most characters of a check: it is worth more whole.
const CHECK: usize = 200;

/// The lesson of `task`, or `None` when it taught nothing: it was cancelled, it goes on,
/// no step got anywhere, or it only brought in another task's change after a conflict.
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
    if store.combines_another(&task.id).await? {
        return Ok(None);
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
        let check = format!(
            "`{}`",
            first_line(s.verify.as_deref().unwrap_or_default(), CHECK)
        );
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

#[cfg(test)]
mod tests {
    use openchef_core::{Importance, PermissionMode};
    use time::OffsetDateTime;

    use super::*;

    fn step(task: &Task, index: u32, title: &str, verify: Option<&str>) -> Step {
        Step {
            task_id: task.id.clone(),
            index,
            title: title.into(),
            prompt: "p".into(),
            files: Vec::new(),
            builds_on: Vec::new(),
            cli: None,
            verify: verify.map(str::to_owned),
            importance: Importance::Normal,
            status: StepStatus::Verified,
            retries: 0,
            verified_commit: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn attempt(task: &Task, step_index: u32, status: AttemptStatus) -> Attempt {
        Attempt {
            id: 0,
            task_id: task.id.clone(),
            step_index,
            role: AttemptRole::Implement,
            agent: "opus".into(),
            runtime: "claude".into(),
            model: String::new(),
            pool: "p".into(),
            status,
            outcome: None,
            started_at: OffsetDateTime::UNIX_EPOCH,
            ended_at: None,
        }
    }

    fn finding(task: &Task, claim: &str, status: &str) -> FindingRow {
        FindingRow {
            id: 0,
            task_id: task.id.clone(),
            step_index: 1,
            phase: "review".into(),
            round: 1,
            attempt_id: None,
            finding: "F1".into(),
            severity: "major".into(),
            file: None,
            line: None,
            contract: None,
            claim: claim.into(),
            evidence: String::new(),
            fix: String::new(),
            status: status.into(),
            note: None,
        }
    }

    /// Every part stands on its own: a step without a check does not cost the others.
    #[test]
    fn a_lesson_tells_what_passed_what_failed_and_what_was_fixed() {
        let mut task =
            crate::policy::tests::test_task(std::path::Path::new("/w"), PermissionMode::Manual);
        task.prompt = "Add the parser\nWith tests.".into();
        task.status = TaskStatus::Done;
        let steps = [
            step(&task, 1, "Write the parser", None),
            step(&task, 2, "Test it", Some("make check")),
            step(&task, 3, "Document it", Some("make check")),
        ];
        let attempts = [
            attempt(&task, 1, AttemptStatus::Failed),
            attempt(&task, 1, AttemptStatus::Failed),
            attempt(&task, 1, AttemptStatus::Succeeded),
        ];
        let findings = [
            finding(&task, "Empty input panics", "fixed"),
            finding(&task, "Names are short", "nit"),
        ];
        assert_eq!(
            text(&task, &steps, &attempts, &findings).unwrap(),
            "Add the parser: done.\n\
             Checks that passed: `make check`.\n\
             Failed attempts: Write the parser (2×).\n\
             Reviewers had this fixed: Empty input panics."
        );
        assert_eq!(text(&task, &steps[..1], &[], &[]), None, "nothing to tell");
    }
}
