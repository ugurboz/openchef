//! `openchef plan [approve|reject|edit] <task>` (§7.5 phase 3, D-037).

use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;

use anyhow::Context as _;
use openchef_api::{Client, EditParams, PlanResult, RejectParams, friendly};
use openchef_config::Paths;
use openchef_engine::plan::Plan;

use crate::cli::{PlanArgs, PlanCommand};
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;

fn api(e: &openchef_api::Error) -> anyhow::Error {
    anyhow::anyhow!(friendly(e))
}

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &PlanArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = Client::dial(&paths.socket, CLIENT_NAME).await?;
        let result = command(&c, out, args).await;
        c.close();
        result
    })
}

async fn command(c: &Client, out: &mut dyn Write, args: &PlanArgs) -> anyhow::Result<i32> {
    match &args.command {
        None => {
            let Some(task) = &args.task else {
                anyhow::bail!("name the task: openchef plan <task>");
            };
            let p = c.plan(task).await.map_err(|e| api(&e))?;
            if args.json {
                report(out, true, &p.plan, "")?;
            } else {
                out.write_all(text(&p).as_bytes())?;
            }
        }
        Some(PlanCommand::Approve { task }) => {
            let t = c.approve_plan(task).await.map_err(|e| api(&e))?;
            let msg = format!(
                "plan approved; task {} is running (follow: openchef logs {} -f)",
                t.id, t.id
            );
            report(out, false, &t, &msg)?;
        }
        Some(PlanCommand::Reject { task, reason }) => {
            let reason = (!reason.is_empty()).then(|| reason.join(" "));
            let t = c
                .reject_plan(&RejectParams {
                    id: task.clone(),
                    reason,
                })
                .await
                .map_err(|e| api(&e))?;
            report(
                out,
                false,
                &t,
                &format!("plan rejected; task {} is cancelled", t.id),
            )?;
        }
        Some(PlanCommand::Edit { task, file }) => {
            let current = c.plan(task).await.map_err(|e| api(&e))?;
            let plan = match file {
                Some(f) => read_plan(f)?,
                None => edit_in_editor(&current.plan)?,
            };
            let p = c
                .edit_plan(&EditParams {
                    id: task.clone(),
                    plan,
                })
                .await
                .map_err(|e| api(&e))?;
            out.write_all(text(&p).as_bytes())?;
        }
    }
    Ok(exit::OK)
}

fn read_plan(path: &Path) -> anyhow::Result<Plan> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("{} is not a plan", path.display()))
}

/// Opens the plan as JSON in the user's editor, the TUI's (`$VISUAL`, `$EDITOR`), and
/// reads it back.
fn edit_in_editor(plan: &Plan) -> anyhow::Result<Plan> {
    let edited = openchef_tui::editor::run(&serde_json::to_string_pretty(plan)?)
        .map_err(|why| anyhow::anyhow!("{why}; the plan is unchanged"))?;
    serde_json::from_str(&edited).context("the edited plan is not a plan")
}

/// The plan as people read it, with the commands that act on it.
pub(crate) fn text(p: &PlanResult) -> String {
    let t = &p.task;
    let mut out = format!("plan for task {} ({}): {}\n", t.id, t.status, p.plan.title);
    if p.plan.steps.is_empty() {
        out.push_str("  (no plan yet)\n");
    }
    for (i, s) in p.plan.steps.iter().enumerate() {
        // Writing to a String cannot fail.
        let _w = writeln!(out, "  {}. {}  [{}]", i + 1, s.title, s.importance);
        let verify = s.verify.as_deref().unwrap_or("none");
        let _w = writeln!(out, "     verify: {verify}");
        if !s.files.is_empty() {
            let _w = writeln!(out, "     files: {}", s.files.join(", "));
        }
        if t.mode == "team" && !s.builds_on.is_empty() {
            let after: Vec<String> = s.builds_on.iter().map(u32::to_string).collect();
            let _w = writeln!(out, "     after: step {}", after.join(", "));
        }
        if let Some(cli) = &s.cli {
            let _w = writeln!(out, "     by: {cli}");
        }
    }
    let open: Vec<&openchef_api::FindingWire> =
        super::tasks::latest_findings(&p.findings, 0, "council")
            .into_iter()
            .filter(|f| f.status == "open")
            .collect();
    if !open.is_empty() {
        let _w = writeln!(out, "council findings still open (decide at approval):");
        for f in open {
            let _w = writeln!(out, "  {}", super::tasks::finding_line(f));
        }
    }
    if t.status == "awaiting_approval" {
        let _w = writeln!(
            out,
            "approve: openchef plan approve {0}   edit: openchef plan edit {0}   reject: openchef plan reject {0}",
            t.id
        );
    }
    out
}
