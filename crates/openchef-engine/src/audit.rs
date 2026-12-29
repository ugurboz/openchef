//! The integration audit's pure parts (§7.5 phase 5, D-042): the auditor's prompt, a
//! failing integrated verification as a blocker, and the fix step built from blockers.

use std::fmt::Write as _;

use openchef_core::{Importance, Step, StepStatus, Task};
use time::OffsetDateTime;

use crate::review::{Finding, Severity};
use crate::verify::Outcome;

/// The contract a failing integrated verification is reported against.
pub const VERIFICATION: &str = "verification";
/// The title of the step that fixes the audit's findings.
pub const FIX_TITLE: &str = "Fix the integration audit's findings";
/// The most output quoted from a failing verification.
const MAX_EVIDENCE: usize = 4_000;

/// The task's importance for its audit: its floor, else the highest step importance.
#[must_use]
pub fn importance(task: &Task, steps: &[Step]) -> Importance {
    steps
        .iter()
        .map(|s| s.importance)
        .fold(task.importance, Importance::at_least)
}

/// Every distinct verification command of the plan, in plan order.
#[must_use]
pub fn commands(steps: &[Step]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in steps.iter().filter_map(|s| s.verify.as_deref()) {
        let v = v.trim();
        if !v.is_empty() && !out.iter().any(|c| c == v) {
            out.push(v.to_owned());
        }
    }
    out
}

/// A failing integrated verification as a blocker (`V1`, `V2`, …).
#[must_use]
pub fn verification_finding(n: usize, command: &str, o: &Outcome) -> Finding {
    let output = o.output.trim_end();
    let tail: String = if output.chars().count() > MAX_EVIDENCE {
        let skip = output.chars().count() - MAX_EVIDENCE;
        format!("…{}", output.chars().skip(skip).collect::<String>())
    } else {
        output.to_owned()
    };
    Finding {
        id: format!("V{n}"),
        severity: Severity::Blocker,
        file: None,
        line: None,
        contract: Some(VERIFICATION.to_owned()),
        claim: format!(
            "`{command}` {} on the integrated work of all steps",
            o.summary()
        ),
        evidence: tail,
        fix: format!("make `{command}` pass without undoing what the steps did"),
    }
}

/// What the auditor looks for when each step had its own reviewer.
const TOGETHER: &str = "\
You are the integration auditor. Other agents implemented the plan below step by step; each \
step was verified and reviewed on its own. Read the whole change and the repository (you \
cannot change anything) and report what only shows when the steps are seen together.

Look for:
";

/// What it looks for when a step had none: then nobody but its author has read the code.
const UNREAD: &str = "\
You are the auditor. The plan below was implemented step by step; each step's own \
verification passed, but not every step was reviewed by another agent. Read the whole change \
and the repository (you cannot change anything) and report its defects. You did not write \
this code: trust neither its comments nor its tests.

Look for:
- each rule the request and the files it names state that the code breaks: go through them \
one by one, with the odd inputs in mind (empty, zero, huge, the wrong type, non-ASCII \
letters, a missing file, many callers at once);
";

/// The auditor's prompt: the plan, the integrated verification, the whole diff, and
/// whether every step was `reviewed` by another agent.
#[must_use]
pub fn prompt(
    task: &Task,
    steps: &[Step],
    commands: &[String],
    reviewed: bool,
    diff: &str,
) -> String {
    let mut plan = String::new();
    for s in steps {
        let scope = if s.files.is_empty() {
            String::new()
        } else {
            format!(" (scope: {})", s.files.join(", "))
        };
        let _w = writeln!(plan, "{}. {}{scope}", s.index, s.title);
    }
    let verify = if commands.is_empty() {
        "none".to_owned()
    } else {
        commands
            .iter()
            .map(|c| format!("`{c}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (role, covered) = if reviewed {
        (
            TOGETHER,
            "Do not repeat what each step's review covers, and do",
        )
    } else {
        (UNREAD, "Do")
    };
    format!(
        "{role}\
         - contracts between steps that do not match (names, types, formats, error handling);\n\
         - a step's work that another step undid, duplicated or left unwired;\n\
         - the overall request not met although every step is;\n\
         - a program no test starts. {} None: a major, with the \
           program's own file as `file`.\n\
         \n\
         Rules:\n\
         - blocker: the request is not met or something breaks; major: a real defect; nit: \
           style or a suggestion. Blockers and majors are fixed now, in one step; nits go to the report.\n\
         - A blocker or major must name its `file` (and `line` when one applies) or a \
           `contract` such as `step 2`; otherwise it counts as a nit.\n\
         - `evidence` quotes the code or gives the failing input; `fix` says what to change.\n\
         - {covered} not invent requirements. What the user changed later in the request wins over the plan.\n\
         - No findings is a valid answer.\n\
         \n\
         Answer with the JSON findings only.\n\
         \n\
         Request: {}\n\nPlan:\n{plan}\nVerification on the integrated work (passed): {verify}\n\n\
         Diff of the whole task:\n{diff}\n",
        crate::prompts::STARTED,
        task.prompt.trim()
    )
}

/// The step that fixes `blockers`, numbered `index`: scoped to their files (unscoped
/// when one has none), verified by every plan command, at the audit's importance.
#[must_use]
pub fn fix_step(
    task: &Task,
    index: u32,
    blockers: &[Finding],
    commands: &[String],
    importance: Importance,
    now: OffsetDateTime,
) -> Step {
    let mut prompt = String::from(
        "The integration audit found these defects in the work of the earlier steps, which \
         are all committed. Fix each one in the current code, keeping what the steps did; \
         change nothing else.\n",
    );
    for f in blockers {
        let place = match (&f.file, f.line, &f.contract) {
            (Some(file), Some(line), _) => format!("{file}:{line}"),
            (Some(file), None, _) => file.clone(),
            (None, _, Some(c)) => c.clone(),
            (None, _, None) => "unlocated".to_owned(),
        };
        let _w = write!(
            prompt,
            "\n- {} [{}] {place}: {}\n  evidence: {}\n  fix: {}\n",
            f.id,
            f.severity.as_str(),
            f.claim,
            f.evidence.trim(),
            f.fix
        );
    }
    let mut files: Vec<String> = Vec::new();
    if blockers.iter().all(|f| f.file.is_some()) {
        for f in blockers.iter().filter_map(|f| f.file.clone()) {
            if !files.contains(&f) {
                files.push(f);
            }
        }
    }
    Step {
        task_id: task.id.clone(),
        index,
        title: FIX_TITLE.to_owned(),
        prompt,
        files,
        builds_on: Vec::new(),
        cli: None,
        verify: (!commands.is_empty()).then(|| commands.join(" && ")),
        importance,
        status: StepStatus::Pending,
        retries: 0,
        verified_commit: None,
        updated_at: now,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{FIX_TITLE, commands, fix_step, prompt, verification_finding};
    use crate::review::{Finding, Severity};
    use openchef_core::{Importance, Step, StepStatus, Task};

    fn task() -> Task {
        let now = time::OffsetDateTime::UNIX_EPOCH;
        Task {
            id: openchef_core::TaskId::generate().unwrap(),
            kind: openchef_core::Kind::Pipeline,
            status: openchef_core::TaskStatus::Reviewing,
            prompt: "p".into(),
            repo_root: std::path::PathBuf::from("/r"),
            base_commit: None,
            mode: openchef_core::Mode::Isolated,
            backend: openchef_core::Backend::Local,
            importance: Importance::High,
            plan_approved_by_user: false,
            conversation: None,
            verify: None,
            agent_pin: None,
            model_pin: None,
            needs: Vec::new(),
            council: false,
            chef_pick: false,
            base_branch: None,
            unattended: false,
            workspace: openchef_core::Workspace::Git,
            permissions: openchef_core::PermissionMode::Manual,
            branch: None,
            worktree: None,
            resume_at: None,
            reason: None,
            created_at: now,
            updated_at: now,
        }
    }

    fn step(verify: Option<&str>) -> Step {
        Step {
            task_id: task().id,
            index: 1,
            title: "t".into(),
            prompt: "p".into(),
            files: Vec::new(),
            builds_on: Vec::new(),
            cli: None,
            verify: verify.map(str::to_owned),
            importance: Importance::Normal,
            status: StepStatus::Verified,
            retries: 0,
            verified_commit: None,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        }
    }

    /// D-151: where no other agent read the steps, the auditor checks rule by rule.
    #[test]
    fn the_auditor_hears_whether_the_steps_were_reviewed() {
        let of = |reviewed| prompt(&task(), &[step(None)], &[], reviewed, "+x");
        let (read, unread) = (of(true), of(false));
        assert!(read.contains("reviewed on its own") && read.contains("Do not repeat what"));
        assert!(!read.contains("one by one"), "{read}");
        assert!(
            unread.contains("one by one, with the odd inputs"),
            "{unread}"
        );
        assert!(!unread.contains("Do not repeat"), "{unread}");
        for text in [read, unread] {
            assert!(text.contains("\n- contracts between steps"), "{text}");
            assert!(text.contains("not invent requirements."), "{text}");
        }
    }

    /// The step that ends the plan is held to a test that starts the program, by who
    /// writes it and by who reads it; the steps before it are not.
    #[test]
    fn the_last_step_starts_the_program() {
        let (t, s) = (task(), step(None));
        let started = "starts it as its user does";
        assert!(!crate::prompts::step_prompt(&t, &s, 2).contains(started));
        assert!(crate::prompts::step_prompt(&t, &s, 1).contains(started));
        let review = |last| crate::review::reviewer_prompt("r", &s, "+x", &[], 1, last);
        assert!(!review(false).contains(started));
        assert!(
            review(true).contains("quoted.\n- This step ends the plan."),
            "{}",
            review(true)
        );
        assert!(prompt(&t, &[s], &[], true, "+x").contains(started));
    }

    fn blocker(id: &str, file: Option<&str>) -> Finding {
        Finding {
            id: id.into(),
            severity: Severity::Blocker,
            file: file.map(str::to_owned),
            line: None,
            contract: Some("step 1".into()),
            claim: "c".into(),
            evidence: "e".into(),
            fix: "f".into(),
        }
    }

    #[test]
    fn distinct_commands_in_plan_order() {
        let steps = [
            step(Some("cargo test")),
            step(None),
            step(Some(" cargo test ")),
            step(Some("npm test")),
        ];
        assert_eq!(commands(&steps), ["cargo test", "npm test"]);
    }

    #[test]
    fn a_failing_verification_is_a_located_blocker() {
        let o = crate::verify::Outcome {
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            output: format!("{}END", "x".repeat(10_000)),
            truncated: false,
            duration: std::time::Duration::ZERO,
        };
        let f = verification_finding(2, "make check", &o);
        assert_eq!((f.id.as_str(), f.severity), ("V2", Severity::Blocker));
        assert_eq!(f.contract.as_deref(), Some("verification"));
        assert!(f.evidence.ends_with("END") && f.evidence.chars().count() <= 4_001);
    }

    #[test]
    fn fix_step_scopes_to_the_blockers_files() {
        let t = task();
        let cmds = vec!["a".to_owned(), "b".to_owned()];
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let s = fix_step(
            &t,
            3,
            &[blocker("F1", Some("x.rs")), blocker("F2", Some("x.rs"))],
            &cmds,
            Importance::High,
            now,
        );
        assert_eq!(
            (s.index, s.title.as_str(), s.files.clone()),
            (3, FIX_TITLE, vec!["x.rs".to_owned()])
        );
        assert_eq!(s.verify.as_deref(), Some("a && b"));
        assert!(s.prompt.contains("F1 [blocker] x.rs: c"));
        let unscoped = fix_step(
            &t,
            3,
            &[blocker("F1", Some("x.rs")), blocker("V1", None)],
            &[],
            Importance::High,
            now,
        );
        assert!(unscoped.files.is_empty() && unscoped.verify.is_none());
        assert!(unscoped.prompt.contains("V1 [blocker] step 1"));
    }
}
