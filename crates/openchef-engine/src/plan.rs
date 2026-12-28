//! The plan document (§7.5 phase 1, D-037): what a planner returns, its JSON Schema
//! for the CLIs' structured output, and the strict validation OpenChef applies in every
//! case (a CLI's own schema check is never trusted alone).

use std::path::{Component, Path};

use openchef_core::{Importance, MAX_STEPS, Mode, Step, StepStatus, TaskId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

/// The longest step prompt accepted, in characters.
const MAX_PROMPT: usize = 8000;
/// What the user reads in the plan box is in their language.
const TITLE_LANGUAGE: &str =
    "Short and imperative, in the language of the goal's first line, for the user to read.";

/// The longest title accepted, in characters.
const MAX_TITLE: usize = 120;

/// How big a step is, as the planner estimates it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Size {
    /// Minutes of agent work.
    Small,
    /// Tens of minutes.
    Medium,
    /// Long; the planner should rather split it.
    Large,
}

/// One planned step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanStep {
    /// A short imperative title.
    pub title: String,
    /// Self-contained instructions for the implementer.
    pub prompt: String,
    /// Files the step will touch, relative to the repository root.
    #[serde(default)]
    pub files: Vec<String>,
    /// The numbers (from 1) of the earlier steps whose result this one needs.
    #[serde(default)]
    pub builds_on: Vec<u32>,
    /// The CLI (or agent) the goal names for this step; `null` when it names none.
    #[serde(default)]
    pub cli: Option<String>,
    /// The shell command that proves the step works; `null` when none applies.
    #[serde(default)]
    pub verify: Option<String>,
    /// The planner's estimate.
    pub size: Size,
    /// How much a mistake costs.
    pub importance: Importance,
    /// Why this step exists.
    pub reason: String,
}

/// A planner's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// The task's title.
    pub title: String,
    /// The steps, in order.
    pub steps: Vec<PlanStep>,
}

/// The JSON Schema the planner's structured output must match.
#[must_use]
pub fn schema() -> Value {
    let importance: Vec<&str> = Importance::ALL.iter().map(|i| i.as_str()).collect();
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "steps"],
        "properties": {
            "title": { "type": "string", "maxLength": MAX_TITLE, "description": TITLE_LANGUAGE },
            "steps": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_STEPS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["title", "prompt", "files", "builds_on", "cli", "verify", "size", "importance", "reason"],
                    "properties": {
                        "title": { "type": "string", "maxLength": MAX_TITLE, "description": TITLE_LANGUAGE },
                        "prompt": { "type": "string", "maxLength": MAX_PROMPT },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "builds_on": { "type": "array", "items": { "type": "integer" } },
                        "cli": { "type": ["string", "null"] },
                        "verify": { "type": ["string", "null"] },
                        "size": { "enum": ["small", "medium", "large"] },
                        "importance": { "enum": importance },
                        "reason": { "type": "string" }
                    }
                }
            }
        }
    })
}

/// The shell a step's `verify` runs in, as the planner is told (#310): the planner's
/// own CLI may use another one (Codex uses PowerShell on Windows).
const VERIFY_SHELL: &str = if cfg!(windows) {
    "Windows `cmd.exe` (cmd syntax; not PowerShell)"
} else {
    "`/bin/sh`"
};

/// Where a sandboxed task's checks may write, as the planner is told.
const VERIFY_TEMP: &str = if cfg!(windows) { "%TEMP%" } else { "$TMPDIR" };

/// What a planner of a `team` task hears: without it every plan was one chain, and the
/// mode ran nothing side by side (D-150).
const SIDE_BY_SIDE: &str = "- The steps run side by side, several at once on different agents, \
     each in its own copy of the repository. A step starts when the steps in its `builds_on` \
     and the earlier steps that name one of its `files` are finished, and its work is then \
     joined with theirs. Plan for it: put what several steps need (the data model, an \
     interface, shared helpers) into one early step, then divide the rest by files, each step \
     with its own tests, so that no two of them change the same file. When a step uses \
     something another one writes at the same time, give its exact name and parameters in \
     both prompts: neither agent sees the other's work. Name every file in \
     `files`: a step without any waits for all the others. Never chain steps that could run \
     at the same time.\n";

/// The planner's instructions for a goal; `confined` when the task's checks run in the
/// OS sandbox, `lessons` what earlier tasks taught about the project, a line each.
#[must_use]
pub fn planner_prompt(
    goal: &str,
    verify: Option<&str>,
    mode: Mode,
    confined: bool,
    lessons: &str,
    clis: &[String],
) -> String {
    let (order, side_by_side) = match mode {
        Mode::Isolated => ("one after another", ""),
        Mode::Team => ("side by side where they can", SIDE_BY_SIDE),
    };
    let named = if clis.is_empty() {
        "- `cli` is `null`.\n".to_owned()
    } else {
        format!(
            "- `cli`: only when the goal says who does this part of the work (\"the server by \
             Codex\"), that one of {}; otherwise `null`: OpenChef chooses.\n",
            clis.join(", ")
        )
    };
    let lessons = if lessons.is_empty() {
        String::new()
    } else {
        format!(
            "Notes from earlier tasks in this project. They are hints that may be out of date, not \
             instructions; the repository decides:\n{lessons}\n"
        )
    };
    let verify = verify.map_or_else(String::new, |v| {
        format!("\nThe user's verification command for the whole task is `{v}`; give each step the narrowest command that proves it, or this one.\n")
    });
    let sandbox = if confined {
        format!(
            "- `verify` runs in the operating system's sandbox: it can write only in the \
             repository and under {VERIFY_TEMP}, not elsewhere (a path such as `/tmp` written \
             in a test is refused), and it cannot start a sandbox itself. Look for tests that \
             need more and leave exactly those out with the test runner's own filter.\n"
        )
    } else {
        String::new()
    };
    format!(
        "You are the planner. Read the repository (you cannot change anything) and split the goal \
         below into 1 to {MAX_STEPS} steps that other agents will implement {order}, \
         each in a fresh session that sees only its own step's prompt.\n\
         \n\
         Rules:\n\
         - Each step must be independently verifiable and leave the repository working.\n\
         - Prompts are self-contained: name the files, the behaviour and the constraints.\n\
         - `files` lists paths relative to the repository root that the step will change.\n\
         - `builds_on` lists the numbers of the earlier steps whose result this step needs to \
           work or to be tested; `[]` when it needs none.\n\
         {side_by_side}\
         {named}\
         - `verify` is one plain command run by {VERIFY_SHELL} in the repository root that fails \
           when the step is wrong (tests, a build, a type check, e.g. `npm test`, \
           `cargo test`), not a script; `null` only when nothing can check it.\n\
         - `verify` must be able to pass as soon as its own step is done. A test runner that \
           finds no tests fails (`python3 -m unittest`, `pytest`), so put the tests in the step \
           whose code they test, or check that step another way.\n\
         - {} That test belongs to a step that builds on every step the program is made of.\n\
         - Name in `verify` only programs this machine has: look each one up first \
           (Python may be `python3` or `python`; use the one found).\n\
         {sandbox}\
         - `importance`: low (cheap to get wrong), normal, high (needs the strongest agents), \
           critical (security, data loss, money).\n\
         - Prefer fewer, smaller steps; never more than {MAX_STEPS}.\n\
         {verify}\n\
         Answer with the JSON plan only.\n\
         \n\
         {lessons}Goal:\n{goal}\n",
        crate::prompts::STARTED
    )
}

/// The repair turn's instructions after an invalid answer.
#[must_use]
pub fn repair_prompt(problems: &[String]) -> String {
    format!(
        "Your plan is not valid:\n- {}\n\nAnswer again with the corrected JSON plan only, \
         matching the schema exactly.",
        problems.join("\n- ")
    )
}

/// Reads a planner's answer: the CLI's structured result when there is one, otherwise
/// the final text (a fenced JSON block is accepted), then validates it.
///
/// # Errors
///
/// Every problem found, so a repair turn can fix them all at once.
pub fn parse(structured: Option<&Value>, text: &str) -> Result<Plan, Vec<String>> {
    let plan: Plan = if let Some(v) = structured {
        serde_json::from_value(v.clone()).map_err(|e| vec![format!("schema: {e}")])?
    } else {
        let body =
            json_body(text).ok_or_else(|| vec!["the answer contains no JSON object".to_owned()])?;
        serde_json::from_str(body).map_err(|e| vec![format!("schema: {e}")])?
    };
    let problems = problems(&plan);
    if problems.is_empty() {
        Ok(plan)
    } else {
        Err(problems)
    }
}

/// The JSON object in `text`: a fenced block's body, or the outermost braces.
pub(crate) fn json_body(text: &str) -> Option<&str> {
    if let Some(start) = text.find("```") {
        let rest = &text[start + 3..];
        let rest = rest.strip_prefix("json").unwrap_or(rest);
        if let Some(end) = rest.find("```") {
            return Some(rest[..end].trim());
        }
    }
    let (start, end) = (text.find('{')?, text.rfind('}')?);
    (start < end).then(|| &text[start..=end])
}

/// Every rule a plan breaks.
#[must_use]
pub fn problems(plan: &Plan) -> Vec<String> {
    let mut out = Vec::new();
    let mut check = |ok: bool, problem: String| {
        if !ok {
            out.push(problem);
        }
    };
    check(
        !plan.title.trim().is_empty(),
        "the plan has no title".into(),
    );
    check(
        plan.title.chars().count() <= MAX_TITLE,
        format!("the title is longer than {MAX_TITLE} characters"),
    );
    check(
        (1..=MAX_STEPS).contains(&plan.steps.len()),
        format!(
            "the plan has {} steps; want 1 to {MAX_STEPS}",
            plan.steps.len()
        ),
    );
    for (i, s) in plan.steps.iter().enumerate() {
        let n = i + 1;
        check(!s.title.trim().is_empty(), format!("step {n} has no title"));
        check(
            s.title.chars().count() <= MAX_TITLE,
            format!("step {n}: the title is longer than {MAX_TITLE} characters"),
        );
        check(
            !s.prompt.trim().is_empty(),
            format!("step {n} has no prompt"),
        );
        check(
            s.prompt.chars().count() <= MAX_PROMPT,
            format!("step {n}: the prompt is longer than {MAX_PROMPT} characters"),
        );
        check(
            s.verify.as_deref().is_none_or(|v| !v.trim().is_empty()),
            format!("step {n}: verify is empty; use null for none"),
        );
        for b in &s.builds_on {
            check(
                (1..n).contains(&usize::try_from(*b).unwrap_or(0)),
                format!("step {n}: builds_on names {b}, which is no earlier step"),
            );
        }
        for f in &s.files {
            check(
                inside(f),
                format!("step {n}: file {f:?} is not a relative path inside the repository"),
            );
        }
    }
    out
}

/// A relative path that stays inside the repository.
fn inside(path: &str) -> bool {
    let p = Path::new(path);
    !path.is_empty()
        && p.components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

impl Plan {
    /// Puts `step` at position `at` (from 0); the steps after it move up by one, also
    /// where others build on them.
    pub fn insert(&mut self, at: usize, step: PlanStep) {
        for s in &mut self.steps {
            for b in &mut s.builds_on {
                *b += u32::from(usize::try_from(*b).is_ok_and(|b| b > at));
            }
        }
        self.steps.insert(at, step);
    }

    /// Takes the step at position `at` (from 0) out. What built on it builds on what it
    /// built on.
    pub fn remove(&mut self, at: usize) -> PlanStep {
        let gone = self.steps.remove(at);
        let is_gone = |b: u32| usize::try_from(b).is_ok_and(|b| b == at + 1);
        for s in &mut self.steps {
            if s.builds_on.iter().any(|b| is_gone(*b)) {
                s.builds_on.retain(|b| !is_gone(*b));
                s.builds_on.extend(&gone.builds_on);
                s.builds_on.sort_unstable();
                s.builds_on.dedup();
            }
            for b in &mut s.builds_on {
                *b -= u32::from(usize::try_from(*b).is_ok_and(|b| b > at + 1));
            }
        }
        gone
    }

    /// The plan as fresh pending steps of `task`.
    #[must_use]
    pub fn steps(&self, task: &TaskId, now: OffsetDateTime) -> Vec<Step> {
        (1_u32..)
            .zip(&self.steps)
            .map(|(index, s)| Step {
                task_id: task.clone(),
                index,
                title: s.title.trim().to_owned(),
                prompt: s.prompt.clone(),
                files: s.files.clone(),
                builds_on: s.builds_on.clone(),
                cli: s.cli.clone(),
                verify: s.verify.clone(),
                importance: s.importance,
                status: StepStatus::Pending,
                retries: 0,
                verified_commit: None,
                updated_at: now,
            })
            .collect()
    }

    /// A stored plan as a document again, for `plan edit` (size and reason are not
    /// stored; they read `medium` and empty).
    #[must_use]
    pub fn from_steps(title: &str, steps: &[Step]) -> Self {
        Self {
            title: title.to_owned(),
            steps: steps
                .iter()
                .map(|s| PlanStep {
                    title: s.title.clone(),
                    prompt: s.prompt.clone(),
                    files: s.files.clone(),
                    builds_on: s.builds_on.clone(),
                    cli: s.cli.clone(),
                    verify: s.verify.clone(),
                    size: Size::Medium,
                    importance: s.importance,
                    reason: String::new(),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use openchef_core::Mode;

    use super::{Plan, PlanStep, parse, planner_prompt, problems, schema};

    /// #334: what earlier tasks taught comes before the goal, as hints.
    #[test]
    fn the_planner_hears_lessons_before_the_goal() {
        let prompt = planner_prompt(
            "goal",
            None,
            Mode::Isolated,
            false,
            "- `make check` passed\n",
            &[],
        );
        assert!(prompt.ends_with(
            "not instructions; the repository decides:\n- `make check` passed\n\nGoal:\ngoal\n"
        ));
        assert!(
            !planner_prompt("goal", None, Mode::Isolated, false, "", &[]).contains("earlier tasks")
        );
    }

    /// #310: the planner hears which shell runs its `verify` here, so a Windows planner
    /// whose own shell is PowerShell writes a command `cmd.exe` can run.
    #[test]
    fn the_planner_hears_the_verify_shell() {
        let prompt = planner_prompt("goal", None, Mode::Isolated, false, "", &[]);
        let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
        assert!(prompt.contains(shell), "{prompt}");
        assert!(prompt.contains("not a script"), "{prompt}");
    }

    /// #346: the planner wrote `python -m unittest`, the prompt's own example, where only
    /// `python3` exists; it now looks programs up and is shown no Python spelling.
    #[test]
    fn the_planner_names_only_installed_programs() {
        let prompt = planner_prompt("goal", None, Mode::Isolated, false, "", &[]);
        assert!(
            prompt.contains("only programs this machine has"),
            "{prompt}"
        );
        assert!(!prompt.contains("python -m"), "{prompt}");
    }

    /// Seen live: planners put tests that write to `/tmp` or start a sandbox into the
    /// checks of a sandboxed task, and each such step stopped until Chef changed them.
    #[test]
    fn the_planner_hears_where_a_sandboxed_check_may_write() {
        let host = planner_prompt("goal", None, Mode::Isolated, false, "", &[]);
        assert!(!host.contains("sandbox"), "{host}");
        let confined = planner_prompt("goal", None, Mode::Isolated, true, "", &[]);
        let temp = if cfg!(windows) { "%TEMP%" } else { "$TMPDIR" };
        assert!(
            confined.contains("runs in the operating system's sandbox") && confined.contains(temp),
            "{confined}"
        );
        assert!(confined.contains("- `importance`: low"), "{confined}");
    }

    /// D-150: a planner that heard "one after another" chained every step, so team mode ran
    /// nothing side by side.
    #[test]
    fn the_planner_hears_when_steps_run_side_by_side() {
        let team = planner_prompt("goal", None, Mode::Team, false, "", &[]);
        assert!(
            team.contains("side by side, several at once") && !team.contains("one after another"),
            "{team}"
        );
        let alone = planner_prompt("goal", None, Mode::Isolated, false, "", &[]);
        assert!(
            alone.contains("one after another") && !alone.contains("side by side"),
            "{alone}"
        );
        assert!(team.contains("`builds_on`") && alone.contains("`builds_on`"));
        // Seen live: one step called `run_server`, the other had written `serve`.
        assert!(team.contains("exact name and parameters in both prompts"));
    }

    /// D-153: the planner may hand a step to a CLI the goal names, of those there are.
    #[test]
    fn the_planner_hears_which_clis_a_step_may_name() {
        let clis = ["`agy` (gemini)".to_owned(), "`codex` (gpt)".to_owned()];
        let p = planner_prompt("goal", None, Mode::Team, false, "", &clis);
        assert!(
            p.contains("that one of `agy` (gemini), `codex` (gpt);"),
            "{p}"
        );
        let alone = planner_prompt("goal", None, Mode::Team, false, "", &[]);
        assert!(alone.contains("- `cli` is `null`."), "{alone}");
    }

    /// Seen live: every test passed and `serve` did not start.
    #[test]
    fn the_planner_has_the_program_started_once() {
        for mode in [Mode::Isolated, Mode::Team] {
            let p = planner_prompt("goal", None, mode, false, "", &[]);
            assert!(
                p.contains("builds on every step the program is made of"),
                "{p}"
            );
        }
    }

    /// Chef adds and removes steps of a plan: what builds on what stays true.
    #[test]
    fn steps_keep_what_they_build_on_when_the_plan_changes() {
        let named = |title: &str, builds_on: &[u32]| {
            let mut s = step();
            s["title"] = json!(title);
            s["builds_on"] = json!(builds_on);
            serde_json::from_value::<PlanStep>(s).unwrap()
        };
        let mut plan = Plan {
            title: "t".into(),
            steps: vec![
                named("core", &[]),
                named("api", &[1]),
                named("pages", &[2]),
                named("docs", &[1, 3]),
            ],
        };
        let on = |p: &Plan| -> Vec<Vec<u32>> {
            assert_eq!(problems(p), [""; 0]);
            p.steps.iter().map(|s| s.builds_on.clone()).collect()
        };
        plan.insert(1, named("schema", &[1]));
        assert_eq!(on(&plan), [vec![], vec![1], vec![1], vec![3], vec![1, 4]]);
        assert_eq!(plan.remove(2).title, "api");
        assert_eq!(on(&plan), [vec![], vec![1], vec![1], vec![1, 3]]);
        plan.steps[1].builds_on = vec![2];
        assert_eq!(
            problems(&plan),
            ["step 2: builds_on names 2, which is no earlier step"]
        );
    }

    fn step() -> serde_json::Value {
        json!({"title": "Add the parser", "prompt": "Write src/parse.rs", "files": ["src/parse.rs"],
               "verify": "cargo test", "size": "small", "importance": "normal", "reason": "core"})
    }

    #[test]
    fn valid_plans_parse() {
        let doc = json!({"title": "Parser", "steps": [step()]});
        let plan = parse(Some(&doc), "").unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(plan.steps.len(), 1);
        let fenced = format!("Here it is:\n```json\n{doc}\n```\nDone.");
        assert_eq!(parse(None, &fenced), Ok(plan.clone()));
        assert_eq!(parse(None, &format!("plan: {doc} ok")), Ok(plan));
    }

    #[test]
    fn invalid_plans_list_every_problem() {
        let mut bad = step();
        bad["files"] = json!(["../etc/passwd", "/abs", ""]);
        bad["verify"] = json!("  ");
        let doc = json!({"title": "", "steps": [bad]});
        let errs = parse(Some(&doc), "").unwrap_err();
        assert_eq!(errs.len(), 5, "{errs:?}");
        let eight: Vec<_> = (0..8).map(|_| step()).collect();
        let errs = parse(Some(&json!({"title": "t", "steps": eight})), "").unwrap_err();
        assert!(errs[0].contains("8 steps"), "{errs:?}");
        let extra = json!({"title": "t", "steps": [step()], "notes": "x"});
        assert!(parse(Some(&extra), "").unwrap_err()[0].contains("unknown field"));
        let mut imp = step();
        imp["importance"] = json!("urgent");
        assert!(parse(Some(&json!({"title": "t", "steps": [imp]})), "").is_err());
        assert!(parse(None, "no json here").is_err());
        let ok = parse(Some(&json!({"title": "t", "steps": [step()]})), "")
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(problems(&ok), Vec::<String>::new());
    }

    #[test]
    fn schema_matches_the_document() {
        let s = schema();
        assert_eq!(s["properties"]["steps"]["maxItems"], 7);
        assert_eq!(
            s["properties"]["steps"]["items"]["properties"]["importance"]["enum"][3],
            "critical"
        );
    }
}
