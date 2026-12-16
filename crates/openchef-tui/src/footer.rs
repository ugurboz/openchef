//! The footer under the input (R6.7c, D-045): the mode line (permission and workspace
//! mode of the next task, as Claude Code shows them), the status line, and the JSON a
//! custom status line command reads (`[tui.statusline] command`).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::json;

use crate::app::{App, Focus};
use crate::view::ACCENT;

const DIM: Color = Color::DarkGray;

/// A permission mode as the mode line shows it: glyph, words, colour.
fn permission_badge(mode: &str) -> (&'static str, String, Style) {
    match mode {
        "acceptEdits" => (
            "⏵⏵ ",
            "accept edits".to_owned(),
            Style::new().fg(Color::Indexed(141)),
        ),
        "plan" => (
            "⏸ ",
            "plan mode".to_owned(),
            Style::new().fg(Color::Indexed(73)),
        ),
        "auto" => (
            "⏵⏵ ",
            "auto mode".to_owned(),
            Style::new().fg(Color::Indexed(110)),
        ),
        "bypassPermissions" => (
            "⏵⏵ ",
            "bypass permissions".to_owned(),
            Style::new().fg(Color::Red),
        ),
        "dontAsk" => ("⊘ ", "don't ask".to_owned(), Style::new().fg(Color::Yellow)),
        other => ("", other.to_owned(), Style::new()),
    }
}

/// The keys of the focused region.
fn keys(app: &App) -> &'static str {
    match app.focus {
        Focus::Agents if app.zoom => "esc all agents · tab tasks",
        Focus::Agents if app.board => "←→ agent · enter full · tab tasks · esc chat",
        Focus::Agents => "↑↓ agent · enter view · tab tasks · esc chat",
        Focus::List => "↑↓ select · enter open · tab next · esc input",
        Focus::Task => "↑↓ scroll · ctrl+o debate · ← tasks · esc input",
        Focus::Input if !app.menu().is_empty() => "↑↓ choose · tab complete · enter run · esc hide",
        Focus::Input => "/ commands · ↑ history · tab agents and tasks",
    }
}

/// `⏵⏵ accept edits · shift+tab · isolated · ctrl+t   <keys of the focused region>`,
/// the keys cut to whole items that fit in `width` (#152).
#[must_use]
pub fn mode_line(app: &App, width: u16) -> Line<'static> {
    let (glyph, words, style) = permission_badge(app.permissions());
    let dim = Style::new().fg(DIM);
    let mut spans = vec![
        Span::styled(format!(" {glyph}{words}"), style),
        Span::styled(" (shift+tab)", dim),
        Span::styled(" · ", dim),
        Span::styled(
            app.mode().to_owned(),
            Style::new().add_modifier(Modifier::BOLD),
        ),
        Span::styled(" (ctrl+t)", dim),
        Span::styled(" · ", dim),
        if app.sandbox || app.away_sandbox() {
            Span::styled(
                if app.sandbox {
                    "▣ sandbox"
                } else {
                    "▣ sandbox (away)"
                },
                Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled("normal", dim)
        },
    ];
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    let keys = fitting(keys(app), usize::from(width).saturating_sub(used + 3));
    if !keys.is_empty() {
        spans.push(Span::styled(format!("   {keys}"), dim));
    }
    Line::from(spans)
}

/// The leading ` · `-separated items of `keys` that fit in `room` characters.
fn fitting(keys: &str, room: usize) -> String {
    let mut out = String::new();
    for item in keys.split(" · ") {
        let next = if out.is_empty() {
            item.to_owned()
        } else {
            format!("{out} · {item}")
        };
        if next.chars().count() > room {
            break;
        }
        out = next;
    }
    out
}

/// ` claude-opus·medium idle`, with ` · saving quota: <step>` down the economy ladder
/// (D-063), ` off`, ` stopped` without a daemon (#319), or ` —` before the daemon
/// answered (D-046). The model is what
/// `openchef chef` shows; the agent's name stands in when the model is unknown.
fn chef(app: &App) -> String {
    if matches!(app.link, crate::app::Link::Down(_)) {
        return " stopped".to_owned();
    }
    let Some(c) = &app.chef else {
        return " —".to_owned();
    };
    let who = match (c.model.as_ref().or(c.agent.as_ref()), &c.effort) {
        (Some(m), Some(e)) => format!(" {m}·{e}"),
        (Some(m), None) => format!(" {m}"),
        (None, _) => String::new(),
    };
    let economy = c
        .economy
        .as_ref()
        .map_or_else(String::new, |e| format!(" · saving quota: {e}"));
    format!("{who} {}{economy}", app.chef_state())
}

/// `◉ Chef <model·effort> <state> · <layout> · N agents · ⚠ N waiting` (D-046); the
/// layout and the count only while agents run.
#[must_use]
pub fn status_line(app: &App) -> Line<'static> {
    let dim = Style::new().fg(DIM);
    let sep = || Span::styled(" · ", dim);
    let agents = app.agents().len();
    let mut spans = vec![
        Span::styled(" ◉ Chef", Style::new().fg(ACCENT)),
        Span::styled(chef(app), dim),
    ];
    if agents > 0 {
        // The layout arranges running agents: it says nothing without one.
        spans.push(sep());
        spans.push(Span::styled(app.layout.to_string(), dim));
        spans.push(sep());
        spans.push(Span::styled(
            format!("{agents} agent{}", if agents == 1 { "" } else { "s" }),
            dim,
        ));
        if !app.board {
            // A button: it stands out, and says its own key.
            let key = if app.input.text().is_empty() {
                " ↓ view "
            } else {
                " /view "
            };
            spans.push(Span::raw("  "));
            spans.push(Span::styled(
                key,
                Style::new()
                    .fg(ACCENT)
                    .add_modifier(Modifier::REVERSED | Modifier::BOLD),
            ));
        }
    }
    for extra in [
        app.options.agent.as_deref(),
        app.options.importance.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        spans.push(sep());
        spans.push(Span::styled(extra.to_owned(), dim));
    }
    let waiting = app.waiting_for_user().count();
    if waiting > 0 {
        spans.push(sep());
        spans.push(Span::styled(
            format!("⚠ {waiting} waiting · /approvals"),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        ));
    }
    let deciding = app.chef_deciding();
    if deciding > 0 {
        spans.push(sep());
        spans.push(Span::styled(format!("Chef deciding {deciding}"), dim));
    }
    Line::from(spans)
}

/// ` #<id>` of the deferred request an event is about (R7.2), or nothing.
fn deferred_id(ev: &openchef_engine::Event) -> String {
    ev.approval
        .as_ref()
        .map_or_else(String::new, |a| format!(" #{}", a.id))
}

/// A notable event as one line for the event line and `ctrl+e`: integration, failover,
/// stagnation, quota waits, requests, task endings. Agent output is not notable. The
/// time is shown at `offset`, the user's local one (#316).
#[must_use]
pub fn happening(ev: &openchef_engine::Event, offset: time::UtcOffset) -> Option<String> {
    use openchef_engine::EventKind;
    let msg = ev.message.as_deref().unwrap_or("");
    let status = ev.status.as_deref().unwrap_or("");
    let step = ev.step.map_or_else(String::new, |s| format!(" step {s}"));
    let what = match ev.kind {
        EventKind::StepIntegrated => format!("{step} integrated ({status})"),
        EventKind::Stagnated => format!("{step} stagnated: {msg}"),
        // Approval events carry the request itself, not a message (#316).
        // #545: what runs for the task (`claude · haiku`), else the event's agent.
        EventKind::ApprovalRequested => format!(
            " {} asks: {}",
            ev.approval
                .as_ref()
                .and_then(|a| a.runs.as_deref())
                .or(ev.agent.as_deref())
                .unwrap_or("an agent"),
            crate::transcript::asked(ev, msg)
        ),
        EventKind::ApprovalDecided => {
            format!(" decided: {}", crate::transcript::decided(ev, msg))
        }
        EventKind::TaskStatus => match status {
            "waiting_quota" => format!(" {}: {msg}", openchef_api::wait_label(msg)),
            "done" => " done".to_owned(),
            "failed" => format!(" failed: {msg}"),
            "needs_attention" => format!(" needs attention: {msg}"),
            "awaiting_approval" => " plan ready for approval".to_owned(),
            _ => return None,
        },
        EventKind::ChefAction => format!(" chef {status}: {msg}"),
        EventKind::DeferredResumed => format!(" finishing deferred request{}", deferred_id(ev)),
        EventKind::DeferredFinished => {
            format!(" deferred request{} {status}: {msg}", deferred_id(ev))
        }
        EventKind::Notice if msg.contains("failover") || msg.contains("switch") => {
            format!(" {msg}")
        }
        EventKind::AttemptStarted
        | EventKind::Agent
        | EventKind::StepStarted
        | EventKind::VerifyStarted
        | EventKind::VerifyFinished
        | EventKind::AttemptEnded
        | EventKind::StepFinished
        | EventKind::Notice
        | EventKind::ReviewStarted
        | EventKind::ReviewFinished
        | EventKind::CouncilStarted
        | EventKind::CouncilFinished
        | EventKind::ArbitrationStarted
        | EventKind::ArbitrationFinished
        | EventKind::AuditStarted
        | EventKind::AuditFinished => return None,
    };
    let at = ev
        .at
        .to_offset(offset)
        .format(time::macros::format_description!("[hour]:[minute]"))
        .unwrap_or_default();
    Some(crate::transcript::first_line(
        &format!("{at} {}{what}", ev.task),
        160,
    ))
}

/// The custom status line's lines, dim, under the built-in one.
#[must_use]
pub fn extra_lines(app: &App) -> Vec<Line<'static>> {
    app.status_extra
        .iter()
        .map(|l| Line::styled(format!(" {l}"), Style::new().fg(DIM)))
        .collect()
}

/// What the custom status line command reads on stdin.
#[must_use]
pub fn status_input(app: &App) -> String {
    let agents: Vec<serde_json::Value> = app
        .agents()
        .iter()
        .map(|a| {
            json!({
                "task": a.task.task.id, "attempt": a.attempt.id, "step": a.attempt.step,
                "role": a.attempt.role, "runtime": a.attempt.runtime, "model": a.attempt.model,
            })
        })
        .collect();
    let focused = agents.get(app.cell_index(agents.len())).cloned();
    let quota: Vec<serde_json::Value> = app
        .quota
        .iter()
        .flat_map(|q| q.pools.iter())
        .map(|p| {
            json!({
                "pool": p.state.pool,
                "health": p.health.to_string(),
                "windows": p.state.windows.iter().map(|w| json!({
                    "name": w.name, "utilization": w.utilization,
                    "resetsAt": w.resets_at.and_then(|t| t
                        .format(&time::format_description::well_known::Rfc3339).ok()),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "cwd": app.cwd,
        "layout": app.layout.to_string(),
        "permissionMode": app.permissions(),
        "workspaceMode": app.mode(),
        "agents": agents,
        "focusedAgent": focused,
        "openTasks": app.tasks.iter().filter(|t| !openchef_api::finished(&t.status)).count(),
        "approvals": app.approvals.len(),
        "quota": quota,
    })
    .to_string()
}
