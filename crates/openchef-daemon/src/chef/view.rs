//! What Chef reads: compact views of tasks and quota, and the digest built from them.

#[allow(clippy::wildcard_imports)]
use super::*;

/// One open task as Chef reads it: never raw output, only what steering needs.
pub(crate) fn task_view(
    d: &openchef_engine::service::Detail,
    tools: &[String],
    merged_into: Option<&str>,
    now: time::OffsetDateTime,
) -> serde_json::Value {
    let t = &d.task;
    let step = d
        .steps
        .iter()
        .find(|s| s.status != openchef_core::StepStatus::Verified)
        .map(|s| format!("{}/{} {}", s.index, d.steps.len(), s.title));
    let running = d
        .attempts
        .iter()
        .filter(|a| a.status == openchef_core::AttemptStatus::Running)
        .map(|a| format!("{} {} on {} ({})", a.role, a.id, a.runs(), a.pool))
        .collect::<Vec<_>>();
    let open: Vec<String> = d
        .findings
        .iter()
        .filter(|f| f.status == "open")
        .map(finding_line)
        .collect();
    serde_json::json!({
        "task": t.id.to_string(),
        "conversation": t.conversation,
        // Two tasks can read alike in their step alone (#684).
        "project": t.repo_root.display().to_string(),
        "request": openchef_engine::service::cut(&t.prompt, DIGEST_ANSWER),
        "started_by": if started_by_chef(&d.chef) { "chef" } else { "user" },
        "workspace": t.workspace.to_string(),
        "sandboxed": t.backend == openchef_core::Backend::Sandbox,
        "status": t.status.to_string(),
        "reason": t.reason,
        "step": step,
        "elapsed_min": (now - t.created_at).whole_minutes(),
        "attempts": d.attempts.len(),
        "running": running,
        "last_tools": tools,
        "open_findings": open,
        "unchecked_steps": unchecked_steps(d),
        "unchanged_steps": unchanged_steps(d),
        "debate_turns": format!("{}/{}", d.debate_turns.0, d.debate_turns.1),
        "plan_approved_by": plan_approved_by(d),
        "merged_into": merged_into,
        "lands_on": lands_on(d, merged_into),
    })
}

/// The branch a merge of this done task goes to, so that Chef can name it in the same step.
fn lands_on<'a>(
    d: &'a openchef_engine::service::Detail,
    merged_into: Option<&str>,
) -> Option<&'a str> {
    let t = &d.task;
    let waits = t.status == TaskStatus::Done
        && t.workspace == openchef_core::Workspace::Git
        && merged_into.is_none();
    t.base_branch.as_deref().filter(|_| waits)
}

/// How much of a step's instructions the digest shows of a plan that waits (D-157).
pub(crate) const PLAN_START: usize = 300;
/// How many of a step's files it names.
const PLAN_FILES: usize = 12;

/// A waiting plan as the digest carries it: enough to present or approve it; the whole
/// instructions are in `task_status`.
pub(crate) fn plan_in_short(steps: &[openchef_core::Step]) -> serde_json::Value {
    let short = |s: &openchef_core::Step| {
        let mut files: Vec<String> = s.files.iter().take(PLAN_FILES).cloned().collect();
        if s.files.len() > PLAN_FILES {
            files.push(format!("+{}", s.files.len() - PLAN_FILES));
        }
        let mut v = serde_json::json!({
            "step": s.index,
            "title": s.title,
            "importance": s.importance.as_str(),
            "instructions_start": openchef_engine::service::cut(&s.prompt, PLAN_START),
        });
        if !files.is_empty() {
            v["files"] = files.into();
        }
        if !s.builds_on.is_empty() {
            v["builds_on"] = s.builds_on.clone().into();
        }
        if let Some(cli) = &s.cli {
            v["cli"] = cli.as_str().into();
        }
        if let Some(verify) = &s.verify {
            v["verify"] = verify.as_str().into();
        }
        v
    };
    steps.iter().map(short).collect()
}

/// Adds the plan to a task that waits for its approval.
pub(crate) fn add_plan(view: &mut serde_json::Value, d: &openchef_engine::service::Detail) {
    if d.task.status == TaskStatus::AwaitingApproval {
        view["plan"] = plan_in_short(&d.steps);
    }
}

/// The first step (from 1) of `plan` that carries only the start of a present step's
/// instructions: Chef copied it from the digest, and the rest would be lost.
pub(super) fn cut_instructions(
    plan: &openchef_engine::plan::Plan,
    now: &[openchef_core::Step],
) -> Option<usize> {
    let cut = |p: &openchef_engine::plan::PlanStep| {
        let start = p.prompt.trim().trim_end_matches(['…', '.']).trim_end();
        let whole = now.iter().any(|s| s.prompt.trim() == p.prompt.trim());
        // Short instructions may begin like others by chance; the digest's are long.
        !whole
            && (PLAN_START / 2..=PLAN_START).contains(&start.chars().count())
            && now.iter().any(|s| s.prompt.trim().starts_with(start))
    };
    plan.steps.iter().position(cut).map(|i| i + 1)
}

/// The finished steps no command ever checked: the same rule as the report (#358).
pub(super) fn unchecked_steps(d: &openchef_engine::service::Detail) -> Vec<u32> {
    d.steps
        .iter()
        .filter(|s| {
            s.status == openchef_core::StepStatus::Verified
                && s.verify.is_none()
                && d.task.verify.is_none()
        })
        .map(|s| s.index)
        .collect()
}

/// The finished steps that changed no file although their plan names files to change.
fn unchanged_steps(d: &openchef_engine::service::Detail) -> Vec<u32> {
    d.attempts
        .iter()
        .filter(|a| {
            a.outcome
                .as_deref()
                .is_some_and(openchef_engine::left_unchanged)
        })
        .map(|a| a.step_index)
        .collect()
}

/// An open finding as Chef reads it: its severity, id, place and what the reviewer said
/// (#623), so Chef can tell the user what it means.
pub(super) fn finding_line(f: &openchef_store::FindingRow) -> String {
    let place = match (&f.file, f.line) {
        (Some(file), Some(line)) => format!(" {file}:{line}"),
        (Some(file), None) => format!(" {file}"),
        (None, _) => String::new(),
    };
    let claim = openchef_engine::service::cut(&f.claim, DIGEST_ANSWER);
    one_line(&format!("[{}] {}{place}: {claim}", f.severity, f.finding))
}

/// Adds Chef's own question about a task that the user has not answered (#629).
pub(crate) fn add_question(
    view: &mut serde_json::Value,
    asked: Option<&openchef_store::MessageRow>,
) {
    if let Some(q) = asked {
        view["asked_user"] = serde_json::json!({
            "conversation": q.conversation,
            "question": one_line(&openchef_engine::service::cut(&q.text, DIGEST_ANSWER)),
            "answers": q.answers,
        });
    }
}

/// How much of each step's final answer a digest carries for a task that just ended;
/// `task_status` carries all of it (the report's limit).
pub(crate) const DIGEST_ANSWER: usize = 300;

/// Adds what each step's agent said at the end (from the report) to a task's view, at
/// most `max` characters each: Chef relays answers the user asked for.
pub(crate) fn add_answers(
    view: &mut serde_json::Value,
    report: &openchef_engine::service::Report,
    max: usize,
) {
    let said: Vec<serde_json::Value> = report
        .steps
        .iter()
        .filter_map(|s| {
            let a = s.answer.as_ref()?;
            let text = openchef_engine::service::cut(&a.text, max);
            Some(serde_json::json!({ "step": s.index, "agent": a.agent, "text": text }))
        })
        .collect();
    if !said.is_empty() {
        view["agent_said"] = serde_json::json!(said);
    }
    let unreviewed: Vec<String> = report
        .skipped_reviews
        .iter()
        .map(|r| one_line(&format!("step {} (0 = the final audit): {}", r.step, r.why)))
        .collect();
    if !unreviewed.is_empty() {
        view["not_reviewed"] = serde_json::json!(unreviewed);
    }
    if !report.hooks_skipped.is_empty() {
        view["hooks_not_run"] = serde_json::json!(report.hooks_skipped);
    }
}

/// Adds a task's requests deferred while the user was away (D-044) to its view: Chef
/// must not report them as done (live test 2026-12-08).
pub(crate) fn add_deferred(view: &mut serde_json::Value, deferred: &[openchef_core::Approval]) {
    let Some(id) = view["task"].as_str() else {
        return;
    };
    let items: Vec<String> = deferred
        .iter()
        .filter(|a| a.task_id.as_ref().is_some_and(|t| t.as_str() == id))
        .map(|a| one_line(&format!("{} {}: {}", a.id, a.kind, a.summary)))
        .collect();
    if !items.is_empty() {
        view["deferred_requests"] = serde_json::json!(items);
    }
}

/// Who let a pipeline's plan run (#312): `user` in the plan box or `openchef plan
/// approve`, `chef` through `approve_plan`, `auto` by `--yes` or `[chef] auto_start`.
/// `None` for a run, or a plan still being made or awaiting approval.
pub(super) fn plan_approved_by(d: &openchef_engine::service::Detail) -> Option<&'static str> {
    let t = &d.task;
    let waiting = matches!(
        t.status,
        TaskStatus::Planning | TaskStatus::AwaitingApproval
    );
    if t.kind != openchef_core::Kind::Pipeline || waiting || d.steps.is_empty() {
        None
    } else if t.plan_approved_by_user {
        Some("user")
    } else if d.chef.iter().any(|c| c.tool == "approve_plan") {
        Some("chef")
    } else {
        Some("auto")
    }
}

/// One pool's quota for the digest.
pub(crate) fn pool_view(p: &openchef_api::PoolQuota) -> serde_json::Value {
    let used: Vec<String> = p
        .state
        .windows
        .iter()
        .map(|w| format!("{} {:.0}%", w.name, w.utilization * 100.0))
        .collect();
    serde_json::json!({ "pool": p.state.pool, "health": p.health.to_string(), "used": used })
}

/// What Chef hears with every digest while the user is away: nothing else tells it, and a
/// question would stop the work until they are back.
const USER_AWAY: &str = "The user is away. Ask them nothing and wait for no answer: start at \
    once, decide each open point as they most likely want it, and say what you assumed when you \
    tell them the result.\n";

/// The role says it too, far above: in English work Chef went over to English in a live job.
const THEIR_LANGUAGE: &str = "Write to the user in the language of user_wrote.\n";

/// The message Chef reads: why it is asked, whether the user is `away`, then the work,
/// quota and requests.
pub(crate) fn digest(
    why: &[String],
    away: bool,
    tasks: &[serde_json::Value],
    pools: &[serde_json::Value],
    pending: &[String],
) -> String {
    let body = serde_json::json!({ "tasks": tasks, "quota": pools, "pending_requests": pending });
    let away = if away { USER_AWAY } else { "" };
    let theirs = tasks.iter().any(|t| t.get("user_wrote").is_some());
    let language = if theirs { THEIR_LANGUAGE } else { "" };
    format!("Digest — {}\n{away}{language}{body}", why.join("; "))
}

/// The user's messages, put before the digest: they come first (R7.O1).
pub(super) fn user_messages(said: &[crate::chat::Said]) -> String {
    if said.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Messages from the user, oldest first. Handle them before anything else and answer each with say.\n",
    );
    for m in said {
        out.push_str("--- conversation ");
        out.push_str(&m.conversation.to_string());
        out.push_str(" (");
        out.push_str(&m.folder);
        out.push_str("), message ");
        out.push_str(&m.id.to_string());
        out.push('\n');
        if m.name.is_none() {
            out.push_str("[this conversation has no name yet: pass name with your say]\n");
        }
        let chosen = m.choices.summary();
        if !chosen.is_empty() {
            out.push_str("[the user's choices for work started here: ");
            out.push_str(&chosen);
            out.push_str("]\n");
        }
        out.push_str(&m.text);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// What Chef does with `call`, for the user's screen: the agent's own words where it gave
/// some, else the tool and its file. `None` for `say`, whose text the user sees anyway.
pub(super) fn doing(call: &openchef_runtime::ToolCall) -> Option<String> {
    let of = |key: &str| {
        let value = call.input.get(key).and_then(serde_json::Value::as_str);
        value.filter(|v| !v.trim().is_empty())
    };
    if let Some(own) = call.name.strip_prefix(super::actor::CHEF_TOOLS) {
        return (own != "say").then(|| own.replace('_', " "));
    }
    let file = || {
        let path = of("file_path").or_else(|| of("notebook_path"))?;
        path.rsplit(['/', '\\']).next()
    };
    let line = match (call.name.as_str(), of("description"), file()) {
        (_, Some(own), _) => own.to_owned(),
        ("Read", None, Some(f)) => format!("reading {f}"),
        ("Edit" | "NotebookEdit", None, Some(f)) => format!("editing {f}"),
        ("Write", None, Some(f)) => format!("writing {f}"),
        ("Bash", None, _) => format!("running {}", of("command").unwrap_or("a command")),
        (tool, None, _) => format!("using {}", tool.rsplit("__").next().unwrap_or(tool)),
    };
    Some(short(&line, 60))
}

/// A message the user wrote while Chef works, for the turn under way (D-134).
pub(super) fn added_message(m: crate::chat::Said) -> String {
    format!(
        "The user wrote while you work. If it changes what you do, change it now.\n{}",
        user_messages(&[m])
    )
}

/// What the failed turns before this one already did, put first (#206).
pub(super) fn already_ran(acted: &BTreeMap<String, String>) -> String {
    if acted.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "Your last turn failed, but these calls already ran and their effects stand; do not repeat them:\n",
    );
    for done in acted.values() {
        out.push_str("- ");
        out.push_str(done);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// The most characters of a request Chef decides that the digest shows.
pub(super) const DECIDED_ON: usize = 4_000;

/// One line, at most 120 characters, for the digest.
pub(super) fn one_line(s: &str) -> String {
    short(s, 120)
}

/// The first line, at most `max` characters. A cut line ends at a word with `…`, and
/// so does a text with more lines.
pub(super) fn short(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("").trim_end();
    let more = s.trim_end().lines().nth(1).is_some();
    if line.chars().count() <= max && !more {
        return line.to_owned();
    }
    let keep = max.saturating_sub(1);
    let head: String = line.chars().take(keep).collect();
    // Mid-word only when the next character is not a space.
    let cut = line.chars().nth(keep).is_some_and(|c| c != ' ');
    let head = match head.rfind(' ') {
        Some(i) if cut && i > head.len() / 2 => &head[..i],
        _ => head.as_str(),
    };
    format!("{}…", head.trim_end())
}
