//! `openchef status|logs|cancel|retry`, ported from Go `internal/cli/tasks.go`.

use std::io::Write;

use anyhow::Context as _;
use openchef_api::{
    Client, FindingWire, ListParams, NOTIFY_EVENT, NOTIFY_WATCH_ENDED, TaskDetail, TaskWire,
    WatchEnded, WatchParams, finished, friendly,
};
use openchef_config::Paths;
use openchef_core::{AttemptRole, AttemptStatus, TaskStatus};
use openchef_engine::{Event, EventKind};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::cli::{LogsArgs, StatusArgs, TaskArgs};
use crate::commands::daemon::{CLIENT_NAME, client_runtime, renewed, report, start_with};
use crate::output::table;
use crate::render::{Renderer, since};
use crate::{Deps, exit};
use openchef_core::text::{first_line, short_sha};

/// A change to one task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    /// `openchef cancel`.
    Cancel,
    /// `openchef retry`.
    Retry,
}

/// A daemon refusal, shown as its message.
fn api(e: &openchef_api::Error) -> anyhow::Error {
    anyhow::anyhow!(friendly(e))
}

/// Dials the daemon. With `deps` (commands that start work) a daemon that is not
/// running is started first, and an idle one from before an update is replaced (D-132).
pub(crate) async fn connect(deps: Option<&Deps>, paths: &Paths) -> anyhow::Result<Client> {
    let dialled = Client::dial(&paths.socket, CLIENT_NAME).await;
    let Some(deps) = deps else {
        return Ok(dialled?);
    };
    let start = deps.start_daemon.as_ref();
    match dialled {
        Err(openchef_api::Error::NotRunning) => {
            start_with(start, paths).await?;
            Ok(Client::dial(&paths.socket, CLIENT_NAME).await?)
        }
        other => renewed(other?, start, paths).await,
    }
}

/// Renders a task's past and live events until it finishes or parks, the daemon goes,
/// or Ctrl-C detaches. Returns the exit code: failure when the task did not succeed.
async fn follow(c: &mut Client, id: &str, r: &mut Renderer<'_>) -> anyhow::Result<i32> {
    let res = c
        .watch(&WatchParams {
            id: id.to_owned(),
            replay: true,
        })
        .await
        .map_err(|e| api(&e))?;
    if res.omitted > 0 {
        r.line(&format!("  · {} earlier events not shown", res.omitted))?;
    }
    for ev in &res.events {
        r.event(ev)?;
    }
    if res.finished && finished(&res.status) {
        r.finish()?;
        return Ok(outcome(&res.status)); // the store's status, not the last logged event
    }
    loop {
        let note = tokio::select! {
            n = c.notification() => n,
            _ = tokio::signal::ctrl_c() => {
                r.line(&format!(
                    "detached; task {id} keeps running (follow: openchef logs {id} -f, stop: openchef cancel {id})"
                ))?;
                return Ok(exit::OK);
            }
        };
        let Some(n) = note else {
            r.finish()?;
            anyhow::bail!(
                "the daemon closed the connection (it may have stopped); the task resumes when it restarts"
            );
        };
        match n.method.as_str() {
            NOTIFY_EVENT => {
                let ev: Event = serde_json::from_value(n.params).context("decode event")?;
                r.event(&ev)?;
                if ev.kind == EventKind::TaskStatus
                    && let Some(status) = ev.status.as_deref()
                    && finished(status)
                {
                    r.finish()?;
                    return Ok(outcome(status));
                }
            }
            NOTIFY_WATCH_ENDED => {
                r.finish()?;
                let reason = serde_json::from_value::<WatchEnded>(n.params)
                    .map_or_else(|_| "the daemon ended the watch".to_owned(), |w| w.reason);
                anyhow::bail!("stopped following task {id}: {reason}");
            }
            _ => {} // notifications of later API versions
        }
    }
}

/// The exit code for a task that stopped producing events in `status`.
fn outcome(status: &str) -> i32 {
    let ok = [
        TaskStatus::Done,
        TaskStatus::WaitingQuota,
        TaskStatus::Running,
        TaskStatus::AwaitingApproval,
    ]
    .iter()
    .any(|s| s.as_str() == status);
    if ok { exit::OK } else { exit::FAILURE }
}

pub(crate) fn logs(out: &mut dyn Write, paths: &Paths, args: &LogsArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let mut c = connect(None, paths).await?;
        let mut r = Renderer::new(out, args.json, false);
        if args.follow {
            let code = follow(&mut c, &args.task, &mut r).await;
            c.close();
            return code;
        }
        let params = WatchParams {
            id: args.task.clone(),
            replay: true,
        };
        let res = match c.watch(&params).await {
            Ok(res) => res,
            Err(e) => {
                c.close();
                return Err(api(&e));
            }
        };
        let unwatched = c.unwatch(&args.task).await;
        c.close();
        unwatched?;
        if res.omitted > 0 {
            r.line(&format!("  · {} earlier events not shown", res.omitted))?;
        }
        for ev in &res.events {
            r.event(ev)?;
        }
        r.finish()?;
        Ok(exit::OK)
    })
}

pub(crate) fn status(out: &mut dyn Write, paths: &Paths, args: &StatusArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = connect(None, paths).await?;
        let result = match &args.task {
            Some(id) => c.get(id).await.map(Ok),
            None => c
                .list(&ListParams {
                    active: !args.all,
                    limit: Some(args.limit),
                })
                .await
                .map(Err),
        };
        c.close();
        match result.map_err(|e| api(&e))? {
            Ok(detail) if args.json => report(out, true, &detail, "")?,
            Ok(detail) => write_detail(out, &detail)?,
            Err(tasks) if args.json => report(out, true, &tasks, "")?,
            Err(tasks) => {
                out.write_all(list_text(&tasks, args.all, OffsetDateTime::now_utc()).as_bytes())?;
            }
        }
        Ok(exit::OK)
    })
}

/// A task's status for tables, with what a done task left open (D-137).
pub(crate) fn state(t: &TaskWire) -> String {
    t.done_note()
        .map_or_else(|| t.status.clone(), |n| format!("{}, {n}", t.status))
}

fn list_text(tasks: &[TaskWire], all: bool, now: OffsetDateTime) -> String {
    if tasks.is_empty() {
        return if all {
            "no tasks yet (run openchef and tell Chef what you want)\n".to_owned()
        } else {
            "no active tasks (openchef status --all shows finished ones)\n".to_owned()
        };
    }
    let mut rows = vec![vec![
        "TASK".to_owned(),
        "STATUS".into(),
        "STARTED".into(),
        "PROMPT".into(),
    ]];
    for t in tasks {
        let started = OffsetDateTime::parse(&t.created_at, &Rfc3339)
            .map_or_else(|_| "-".to_owned(), |at| since(at, now));
        rows.push(vec![
            t.id.clone(),
            state(t),
            started,
            first_line(&t.prompt, 60),
        ]);
    }
    table(&rows)
}

/// `15:04 UTC Jan 2`.
fn short_time(rfc3339: &str) -> String {
    let format = time::macros::format_description!(
        "[hour]:[minute] UTC [month repr:short] [day padding:none]"
    );
    OffsetDateTime::parse(rfc3339, &Rfc3339)
        .ok()
        .and_then(|t| t.to_offset(time::UtcOffset::UTC).format(&format).ok())
        .unwrap_or_else(|| rfc3339.to_owned())
}

fn write_detail(out: &mut dyn Write, d: &TaskDetail) -> std::io::Result<()> {
    let t = &d.task;
    write!(out, "task     {} ({}", t.id, t.kind)?;
    if t.mode != "isolated" {
        write!(out, ", {}", t.mode)?;
    }
    if t.importance != "normal" {
        write!(out, ", {} importance", t.importance)?;
    }
    if t.unattended {
        write!(out, ", unattended")?;
    }
    match t.workspace.as_str() {
        "folder" => write!(out, ", folder tracked by OpenChef")?,
        "plain" => write!(out, ", folder not tracked")?,
        _ => {}
    }
    let reason = t.reason.as_deref().filter(|r| !r.is_empty());
    // A full pool is tried again every 30 s: no reset to wait for (#503).
    let session = t.status == "waiting_quota"
        && reason.is_some_and(|r| openchef_api::wait_label(r) != "waiting for quota");
    if session {
        write!(out, ")\nstatus   waiting for a free session")?;
    } else {
        write!(out, ")\nstatus   {}", t.status)?;
    }
    if let Some(reason) = reason {
        let sep = if t.status == "done" { " · " } else { ": " };
        write!(out, "{sep}{reason}")?;
    }
    if let Some(at) = t.resume_at.as_ref().filter(|_| !session) {
        write!(out, " (resumes {})", short_time(at))?;
    }
    write!(out, "\nrepo     {}\n", t.repo)?;
    if t.workspace == "folder" {
        writeln!(
            out,
            "limits   {}",
            openchef_engine::service::untracked_note()
        )?;
    }
    if let Some(branch) = &t.branch {
        writeln!(
            out,
            "branch   {branch}\nworktree {}",
            t.worktree.as_deref().unwrap_or("-")
        )?;
    }
    writeln!(out, "prompt   {}", first_line(&t.prompt, 100))?;
    if d.debate_turns > 0 {
        writeln!(
            out,
            "debate   {} of {} turns",
            d.debate_turns, d.debate_budget
        )?;
    }
    writeln!(out)?;
    // Step 0: the planner and the plan council; the audit follows the steps.
    let council = latest_findings(&d.findings, 0, "council");
    let audit = AttemptRole::Audit.as_str();
    if !council.is_empty() || d.attempts.iter().any(|a| a.step == 0 && a.role != audit) {
        writeln!(out, "plan")?;
        write_attempts(out, d, 0, |role| role != audit)?;
        write_findings(out, &council)?;
    }
    for s in &d.steps {
        write!(out, "step {}  {:<8} {}", s.index, s.status, s.title)?;
        if let Some(commit) = &s.commit {
            write!(out, "  ({})", short_sha(commit))?;
        }
        writeln!(out)?;
        write_attempts(out, d, s.index, |_| true)?;
        write_findings(out, &latest_findings(&d.findings, s.index, "review"))?;
    }
    let audited = latest_findings(&d.findings, 0, "audit");
    if !audited.is_empty() || d.attempts.iter().any(|a| a.role == audit) {
        writeln!(out, "audit")?;
        write_attempts(out, d, 0, |role| role == audit)?;
        write_findings(out, &audited)?;
    }
    if !d.chef.is_empty() {
        writeln!(out, "chef")?;
        for c in &d.chef {
            writeln!(
                out,
                "  ◉ {} {}: {}",
                c.agent,
                c.tool,
                first_line(&c.message, 100)
            )?;
        }
    }
    Ok(())
}

/// The attempts at `step`, with their role unless they implement.
fn write_attempts(
    out: &mut dyn Write,
    d: &TaskDetail,
    step: u32,
    role: impl Fn(&str) -> bool,
) -> std::io::Result<()> {
    for a in d
        .attempts
        .iter()
        .filter(|a| a.step == step && role(&a.role))
    {
        write!(out, "  attempt {}  ", a.id)?;
        if a.role != AttemptRole::Implement.as_str() {
            write!(out, "{} ", a.role)?;
        }
        // #545: what runs (D-097), else the agent from an older daemon.
        let runs = match (a.runtime.as_str(), a.model.as_str()) {
            ("", _) => a.agent.clone(),
            (runtime, "") => runtime.to_owned(),
            (runtime, model) => format!("{runtime} · {model}"),
        };
        write!(out, "{runs} on {}: {}", a.pool, a.status)?;
        if let Some(outcome) = a.outcome.as_deref().filter(|o| !o.is_empty())
            && a.status != AttemptStatus::Succeeded.as_str()
        {
            write!(out, " ({})", first_line(outcome, 80))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

/// Each finding of step `step` as its latest round left it: a finding the reviewer
/// reports again in a later round keeps its id.
pub(crate) fn latest_findings<'f>(
    all: &'f [FindingWire],
    step: u32,
    phase: &str,
) -> Vec<&'f FindingWire> {
    let mut latest: Vec<&FindingWire> = Vec::new();
    for f in all.iter().filter(|f| f.step == step && f.phase() == phase) {
        match latest.iter_mut().find(|l| l.id == f.id) {
            Some(l) if f.round >= l.round => *l = f,
            Some(_) => {}
            None => latest.push(f),
        }
    }
    latest
}

/// One finding that still needs a person: status, id, severity, place, claim and the
/// rebuttal or ruling, if any.
pub(crate) fn finding_line(f: &FindingWire) -> String {
    let place = match (&f.file, f.line, &f.contract) {
        (Some(file), Some(line), _) => format!("{file}:{line}"),
        (Some(file), None, _) => file.clone(),
        (None, _, Some(contract)) => contract.clone(),
        (None, _, None) => "-".to_owned(),
    };
    let note = f
        .note
        .as_deref()
        .filter(|n| !n.is_empty())
        .map_or_else(String::new, |n| format!(" ({})", first_line(n, 80)));
    format!(
        "{:<8} {} {:<7} {place}  {}{note}",
        f.status,
        f.id,
        f.severity,
        first_line(&f.claim, 80)
    )
}

/// The outcome of a step's review (or, for step 0, the plan council): a count per
/// status, then every finding still needing a person (open or disputed); nits are only
/// counted.
fn write_findings(out: &mut dyn Write, findings: &[&FindingWire]) -> std::io::Result<()> {
    if findings.is_empty() {
        return Ok(());
    }
    let counts: Vec<String> = ["open", "disputed", "dismissed", "fixed", "nit"]
        .into_iter()
        .filter_map(|status| {
            let n = findings.iter().filter(|f| f.status == status).count();
            (n > 0).then(|| format!("{n} {status}"))
        })
        .collect();
    writeln!(out, "  findings {}", counts.join(", "))?;
    for f in findings
        .iter()
        .filter(|f| f.status == "open" || f.status == "disputed")
    {
        writeln!(out, "    {}", finding_line(f))?;
    }
    Ok(())
}

pub(crate) fn act(
    out: &mut dyn Write,
    paths: &Paths,
    args: &TaskArgs,
    action: Action,
) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = connect(None, paths).await?;
        let result = match action {
            Action::Cancel => c.cancel(&args.task).await,
            Action::Retry => c.retry(&args.task).await,
        };
        c.close();
        let t = result.map_err(|e| api(&e))?;
        let text = match action {
            Action::Cancel => format!("task {} cancelled", t.id),
            Action::Retry => format!(
                "task {} restarted; follow it with: openchef logs {} -f",
                t.id, t.id
            ),
        };
        report(out, args.json, &t, &text)?;
        Ok(exit::OK)
    })
}

/// `openchef undo`: puts a folder task's folder back as it was before the task (D-049),
/// and says where the folder as it was just before is kept.
pub(crate) fn undo(out: &mut dyn Write, paths: &Paths, args: &TaskArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = connect(None, paths).await?;
        let result = c.undo(&args.task).await;
        c.close();
        let u = result.map_err(|e| api(&e))?;
        let text = format!(
            "{} is back as it was before task {}\nthe folder as it was before the undo is kept \
             as {}; to bring it back: {}\n{}\n{}",
            u.task.repo,
            u.task.id,
            short_sha(&u.saved),
            u.recover,
            openchef_engine::service::untracked_note(),
            openchef_engine::service::UNDO_NOTE
        );
        report(out, args.json, &u, &text)?;
        Ok(exit::OK)
    })
}

/// `openchef diff`: what a task changed, as git writes it.
pub(crate) fn diff(out: &mut dyn Write, paths: &Paths, args: &TaskArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = connect(None, paths).await?;
        let result = c.diff(&args.task).await;
        c.close();
        let d = result.map_err(|e| api(&e))?;
        report(out, args.json, &d, d.patch.trim_end())?;
        Ok(exit::OK)
    })
}

/// `openchef merge`: brings a done task's branch into the user's branch. A conflict
/// fails with its files; nothing changed.
pub(crate) fn merge(out: &mut dyn Write, paths: &Paths, args: &TaskArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = connect(None, paths).await?;
        let result = c.merge(&args.task).await;
        c.close();
        let m = result.map_err(|e| api(&e))?;
        let branch = m.task.branch.as_deref().unwrap_or("");
        let into = m.into.as_deref().unwrap_or("HEAD");
        let commit = short_sha(m.commit.as_deref().unwrap_or(""));
        let text = match m.outcome.as_str() {
            "fast_forward" => format!("fast-forwarded {into} to {branch} ({commit})"),
            "merge" => format!("merged {branch} into {into} ({commit})"),
            "nothing" => format!("task {} changed no file; nothing to merge", m.task.id),
            "in_place" => format!(
                "task {} worked in {} itself; nothing to merge (undo: openchef undo {})",
                m.task.id, m.task.repo, m.task.id
            ),
            _ => format!(
                "merging {branch} into {into} conflicts in {}; nothing was changed",
                m.conflicts.join(", ")
            ),
        };
        let text = if m.hooks_skipped.is_empty() {
            text
        } else {
            format!(
                "{text}\n{}",
                openchef_engine::service::hooks_note(&m.hooks_skipped)
            )
        };
        report(out, args.json, &m, &text)?;
        Ok(if m.outcome == "conflict" {
            exit::FAILURE
        } else {
            exit::OK
        })
    })
}

/// How the TUI dials the daemon: like the task commands, starting it when it is not
/// running (§3), but only on [`openchef_tui::Dial::Start`]: when the TUI opens and when
/// the user asks (#606). A redial after the daemon went away does not start it, so
/// `openchef daemon stop` is not undone by an open TUI. Errors are the user-facing
/// text; a start that failed stays the reason while the daemon is not running (#483),
/// so "not running" does not hide why.
pub(crate) fn tui_connect(deps: &Deps, paths: &Paths) -> openchef_tui::Connect {
    let (start, paths) = (deps.start_daemon.clone(), paths.clone());
    let failed: std::sync::Arc<std::sync::Mutex<Option<String>>> = std::sync::Arc::default();
    std::sync::Arc::new(move |dial: openchef_tui::Dial| {
        let (start, paths, failed) = (start.clone(), paths.clone(), failed.clone());
        Box::pin(async move {
            let keep = |e: &anyhow::Error| {
                let why = format!("{}{}", openchef_tui::NOT_STARTED, not_started(&paths, e));
                if let Ok(mut f) = failed.lock() {
                    *f = Some(why.clone());
                }
                why
            };
            let dialled = match Client::dial(&paths.socket, CLIENT_NAME).await {
                Err(openchef_api::Error::NotRunning) if dial == openchef_tui::Dial::Start => {
                    if let Err(e) = start_with(start.as_ref(), &paths).await {
                        return Err(keep(&e));
                    }
                    Client::dial(&paths.socket, CLIENT_NAME).await
                }
                Err(openchef_api::Error::NotRunning) => {
                    let why = failed.lock().ok().and_then(|f| f.clone());
                    return Err(why.unwrap_or_else(|| friendly(&openchef_api::Error::NotRunning)));
                }
                other => other,
            };
            let mut client = dialled.map_err(|e| friendly(&e))?;
            if dial == openchef_tui::Dial::Start {
                client = renewed(client, start.as_ref(), &paths)
                    .await
                    .map_err(|e| keep(&e))?;
            }
            // A daemon that runs again, started here or by hand, has left that failure.
            if let Ok(mut f) = failed.lock() {
                *f = None;
            }
            Ok(client)
        })
    })
}

/// Why the daemon did not start, in a line the TUI can show: the configuration's
/// problems when it does not load (what `openchef doctor` lists), else the start error.
fn not_started(paths: &Paths, e: &anyhow::Error) -> String {
    match openchef_config::Config::load(&paths.config) {
        Err(openchef_config::Error::Invalid { problems, .. }) => {
            format!("config.toml is invalid: {}", problems.join(" · "))
        }
        Err(
            bad @ (openchef_config::Error::Read { .. }
            | openchef_config::Error::Write { .. }
            | openchef_config::Error::Syntax { .. }),
        ) => bad.to_string(),
        Err(
            openchef_config::Error::NotFound { .. }
            | openchef_config::Error::Encode(_)
            | openchef_config::Error::Registry { .. }
            | openchef_config::Error::NoHome,
        )
        | Ok(_) => format!("{e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// #503: `openchef status` says a task in a full pool waits for a free session,
    /// with no resume time (the router tries again every 30 s), and keeps the quota
    /// wording and its reset time for a real quota wait.
    #[test]
    fn status_says_a_full_pool_waits_for_a_free_session() {
        let detail = |reason: &str| -> TaskDetail {
            serde_json::from_value(serde_json::json!({
                "task": {"id": "3p06wmvcf0", "kind": "run", "status": "waiting_quota",
                         "prompt": "p", "repo": "/r", "permissionMode": "acceptEdits",
                         "reason": reason, "resumeAt": "2026-12-14T21:34:00Z",
                         "createdAt": "2026-12-14T21:00:00Z",
                         "updatedAt": "2026-12-14T21:00:00Z"},
                "steps": [], "attempts": [], "driving": false
            }))
            .unwrap()
        };
        let status = |d: &TaskDetail| {
            let mut out = Vec::new();
            write_detail(&mut out, d).unwrap();
            let s = String::from_utf8(out).unwrap();
            s.lines()
                .find(|l| l.starts_with("status"))
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            status(&detail("haiku: claude is full (2/2 sessions)")),
            "status   waiting for a free session: haiku: claude is full (2/2 sessions)"
        );
        let quota = status(&detail("claude: 5h limit"));
        assert!(
            quota.starts_with("status   waiting_quota: claude: 5h limit (resumes "),
            "{quota}"
        );
    }

    /// #679, D-137: the list says what a done task left open, without the why.
    #[test]
    fn the_list_says_what_a_done_task_left_open() {
        let task = |reason: Option<&str>| -> TaskWire {
            serde_json::from_value(serde_json::json!({
                "id": "3p06wmvcf0", "kind": "run", "status": "done", "prompt": "p",
                "repo": "/r", "permissionMode": "acceptEdits", "reason": reason,
                "createdAt": "2026-12-14T21:00:00Z", "updatedAt": "2026-12-14T21:00:00Z"
            }))
            .unwrap()
        };
        let row = |reason| list_text(&[task(reason)], true, OffsetDateTime::UNIX_EPOCH);
        assert!(row(None).contains("  done  "));
        assert!(row(Some("changed no file")).contains("done, changed no file  "));
        let missed = row(Some("goal not reached: the menu is in English"));
        assert!(missed.contains("done, goal not reached  "), "{missed}");
    }

    /// #545: an attempt names what runs (`claude · haiku`), not the agent's config name,
    /// and an older daemon's attempt with no runtime keeps the agent.
    #[test]
    fn status_names_what_runs_for_an_attempt() {
        let detail = |runtime: &str, model: &str| -> TaskDetail {
            serde_json::from_value(serde_json::json!({
                "task": {"id": "vh3dsdn5jn", "kind": "run", "status": "running",
                         "prompt": "p", "repo": "/r", "permissionMode": "acceptEdits",
                         "createdAt": "2026-12-16T00:00:00Z",
                         "updatedAt": "2026-12-16T00:00:00Z"},
                "steps": [],
                "attempts": [{"id": 16, "step": 0, "role": "implement", "agent": "opus",
                              "runtime": runtime, "model": model, "pool": "claude",
                              "status": "running", "startedAt": "2026-12-16T00:00:00Z"}],
                "driving": false
            }))
            .unwrap()
        };
        let attempt = |d: &TaskDetail| {
            let mut out = Vec::new();
            write_detail(&mut out, d).unwrap();
            let s = String::from_utf8(out).unwrap();
            s.lines()
                .find(|l| l.starts_with("  attempt"))
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            attempt(&detail("claude", "haiku")),
            "  attempt 16  claude · haiku on claude: running"
        );
        assert_eq!(
            attempt(&detail("claude", "")),
            "  attempt 16  claude on claude: running"
        );
        assert_eq!(
            attempt(&detail("", "")),
            "  attempt 16  opus on claude: running"
        );
    }

    /// The TUI starts a daemon that is not running only when it opens and when the user
    /// asks (#606): a daemon gone later (`openchef daemon stop`) stays stopped on a
    /// redial, and the TUI says so.
    #[tokio::test]
    async fn tui_starts_the_daemon_only_when_asked() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::in_home(home.path()).unwrap();
        let starts = Arc::new(AtomicUsize::new(0));
        let mut deps = Deps::system();
        let counted = Arc::clone(&starts);
        deps.start_daemon = Some(Arc::new(move |_: &Paths| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }));
        let connect = tui_connect(&deps, &paths);
        assert!(
            connect(openchef_tui::Dial::Start).await.is_err(),
            "no daemon in the test"
        );
        assert_eq!(
            starts.load(Ordering::SeqCst),
            1,
            "started when the TUI opens"
        );
        let again = connect(openchef_tui::Dial::Again)
            .await
            .err()
            .unwrap_or_default();
        assert_eq!(starts.load(Ordering::SeqCst), 1, "not started on a redial");
        assert!(again.contains("not running"), "{again}");
        assert!(connect(openchef_tui::Dial::Start).await.is_err());
        assert_eq!(
            starts.load(Ordering::SeqCst),
            2,
            "started when the user asks"
        );
    }

    /// D-132: an idle daemon from before an update is stopped and started anew when the TUI
    /// opens; one that works, or of this version, stays, and so does any on a redial.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_old_idle_daemon_is_replaced() {
        let now = env!("CARGO_PKG_VERSION");
        let idle = "idle";
        for (version, task, chef, dial, renews) in [
            (
                "0.0.9",
                "waiting_quota",
                idle,
                openchef_tui::Dial::Start,
                true,
            ),
            ("0.0.9", "running", idle, openchef_tui::Dial::Start, false),
            (
                "0.0.9",
                "waiting_quota",
                "thinking",
                openchef_tui::Dial::Start,
                false,
            ),
            (
                "0.0.9",
                "waiting_quota",
                idle,
                openchef_tui::Dial::Again,
                false,
            ),
            (now, "waiting_quota", idle, openchef_tui::Dial::Start, false),
        ] {
            let home = tempfile::tempdir().unwrap();
            let paths = Paths::in_home(home.path()).unwrap();
            paths.ensure_dirs().unwrap();
            let daemon = |version: &str| openchef_daemon::Options {
                paths: paths.clone(),
                version: version.to_owned(),
                methods: works_on(task, chef),
                on_stop: None,
                init: None,
                shutdown: tokio_util::sync::CancellationToken::new(),
            };
            let stop = daemon(version);
            let shutdown = stop.shutdown.clone();
            let old = tokio::spawn(openchef_daemon::run(stop));
            answers(&paths).await;

            let new = daemon(now);
            let ends = [shutdown, new.shutdown.clone()];
            let new = Arc::new(std::sync::Mutex::new(Some(new)));
            let started = Arc::new(std::sync::Mutex::new(None));
            let handle = Arc::clone(&started);
            let mut deps = Deps::system();
            deps.start_daemon = Some(Arc::new(move |p: &Paths| {
                let options = new.lock().unwrap().take().unwrap();
                *handle.lock().unwrap() = Some(tokio::spawn(openchef_daemon::run(options)));
                let p = p.clone();
                tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(answers(&p));
                });
                Ok(())
            }));
            let client = tui_connect(&deps, &paths)(dial).await.unwrap();
            let case = format!("{version} {task} {chef} {dial:?}");
            let expected = if renews { now } else { version };
            assert_eq!(client.daemon.daemon_version, expected, "{case}");
            assert_eq!(started.lock().unwrap().is_some(), renews, "{case}");
            assert!(renews || !old.is_finished(), "{case}");
            client.close();
            for end in ends {
                end.cancel();
            }
            // Before the home goes: on Windows a daemon stops through its socket file.
            let new = started.lock().unwrap().take();
            for daemon in [Some(old), new].into_iter().flatten() {
                daemon.await.unwrap().unwrap();
            }
        }
    }

    /// `task/list` with one task in `task` and Chef in the state `chef`.
    fn works_on(
        task: &'static str,
        chef: &'static str,
    ) -> std::collections::HashMap<String, openchef_daemon::Method> {
        let answer = |v: serde_json::Value| -> openchef_daemon::Method {
            Arc::new(move |_conn, _params, _cancel| {
                let v = v.clone();
                Box::pin(async move { Ok(v) })
            })
        };
        let tasks = serde_json::json!([{"id": "3p06wmvcf0", "kind": "run", "status": task,
            "prompt": "p", "repo": "/r", "permissionMode": "acceptEdits",
            "createdAt": "2026-12-14T21:00:00Z", "updatedAt": "2026-12-14T21:00:00Z"}]);
        let status = serde_json::json!({"state": chef, "turns": 0, "rotations": 0});
        std::collections::HashMap::from([
            (openchef_api::METHOD_TASK_LIST.to_owned(), answer(tasks)),
            (openchef_api::METHOD_CHEF_STATUS.to_owned(), answer(status)),
        ])
    }

    /// Waits until a daemon answers.
    async fn answers(paths: &Paths) {
        for _ in 0..200 {
            if let Ok(c) = Client::dial(&paths.socket, "test").await {
                c.close();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("no daemon answers");
    }

    /// #483: a start that failed over an invalid `config.toml` says which problem, and
    /// stays the reason on every redial instead of "not running".
    #[tokio::test]
    async fn a_failed_start_stays_the_reason() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::in_home(home.path()).unwrap();
        std::fs::write(
            &paths.config,
            "[pools.paid]\nprovider = \"anthropic\"\nbilling = \"api\"\n\
             api_key_env = \"ANTHROPIC_API_KEY\"\n",
        )
        .unwrap();
        let mut deps = Deps::system();
        deps.start_daemon = Some(Arc::new(|_: &Paths| {
            Err(anyhow::anyhow!(
                "daemon: exited during start (exit status: 1)"
            ))
        }));
        let connect = tui_connect(&deps, &paths);
        let first = connect(openchef_tui::Dial::Start)
            .await
            .err()
            .unwrap_or_default();
        let why = first
            .strip_prefix(openchef_tui::NOT_STARTED)
            .unwrap_or_else(|| panic!("{first}"));
        assert!(
            why.starts_with("config.toml is invalid: pools.paid: an api pool needs"),
            "{why}"
        );
        let again = connect(openchef_tui::Dial::Again)
            .await
            .err()
            .unwrap_or_default();
        assert_eq!(again, first, "the reason stays on a redial");
    }
}
