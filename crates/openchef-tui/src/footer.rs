//! The footer under the input (R6.7c, D-045): the mode line (permission and workspace
//! mode of the next task, as Claude Code shows them), the status line, and the JSON a
//! custom status line command reads (`[tui.statusline] command`).

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::json;

use crate::app::App;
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
        "dontAsk" => (
            "⊘ ",
            "don't ask".to_owned(),
            Style::new().fg(crate::view::WARN),
        ),
        other => ("", other.to_owned(), Style::new()),
    }
}

/// `⏵⏵ accept edits ▾   steps in turn ▾   This computer ▾   Away ○─`: each one clicks
/// (shift+tab, ctrl+t, /sandbox and /away still work, unshown).
#[must_use]
pub fn mode_line(app: &App, area: ratatui::layout::Rect) -> Line<'static> {
    use crate::click::Target;
    let (glyph, words, style) = permission_badge(app.permissions());
    let dim = Style::new().fg(DIM);
    let away = app.away.is_some_and(|w| w.on);
    let place = if app.sandbox {
        Span::styled(
            "▣ Sandbox ▾",
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        )
    } else if app.away_sandbox() {
        Span::styled(
            "▣ Sandbox while away ▾",
            Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
        )
    } else {
        // Not "This Mac": the same words on Windows and Linux (#704).
        Span::styled("This computer ▾", dim)
    };
    let gap = || (Span::raw("   "), None);
    crate::click::line(
        vec![
            (
                Span::styled(format!(" {glyph}{words} ▾"), style),
                Some(Target::Permissions),
            ),
            gap(),
            (
                Span::styled(format!("steps {} ▾", mode_words(app.mode())), dim),
                Some(Target::Mode),
            ),
            gap(),
            (place, Some(Target::Sandbox)),
            gap(),
            (
                Span::styled(
                    "Away ",
                    if away {
                        Style::new().add_modifier(Modifier::BOLD)
                    } else {
                        dim
                    },
                ),
                Some(Target::Away),
            ),
            (
                Span::styled(
                    if away { "─●" } else { "○─" },
                    if away {
                        Style::new().fg(crate::view::ACCENT)
                    } else {
                        dim
                    },
                ),
                Some(Target::Away),
            ),
        ],
        area,
        &app.hits,
    )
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
    let economy = c.economy.as_ref().map_or_else(String::new, |e| {
        format!(" · saving quota: {}", economy_words(e))
    });
    format!("{who} {}{economy}", app.chef_state())
}

/// A workspace mode (`isolated`, `team`) as people read it (#704).
#[must_use]
pub fn mode_words(mode: &str) -> &str {
    match mode {
        "isolated" => "in turn",
        "team" => "in parallel",
        other => other,
    }
}

/// What a step of Chef's economy ladder (D-063) means, for people: the daemon sends its
/// internal name (#704).
#[must_use]
pub fn economy_words(step: &str) -> &str {
    match step {
        "slow heartbeat" => "Chef checks in less often",
        "triggers only" => "Chef only reacts to events",
        "lower effort" => "Chef thinks less",
        "cheaper model" => "Chef uses a cheaper model",
        other => other,
    }
}

/// `⚠ N waiting · ◉ Chef <model·effort> <state> · N agents` (D-046); the count only
/// while agents run. What waits for the user comes first: the line is cut at its end.
#[must_use]
pub fn status_line(app: &App) -> Line<'static> {
    let dim = Style::new().fg(DIM);
    let sep = || Span::styled(" · ", dim);
    let agents = app.agents().len();
    let mut spans = Vec::new();
    let waits = match (app.waiting_for_user().count(), app.plans_waiting()) {
        (0, 0) => None,
        (0, 1) => Some(" ⚠ 1 plan waiting · /plan".to_owned()),
        (0, n) => Some(format!(" ⚠ {n} plans waiting · /plan")),
        (n, _) => Some(format!(" ⚠ {n} waiting · /approvals")),
    };
    if let Some(waits) = waits {
        spans.push(Span::styled(
            waits,
            Style::new()
                .fg(crate::view::WARN)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" ·", dim));
    }
    spans.push(Span::styled(" ◉ Chef", Style::new().fg(ACCENT)));
    spans.push(Span::styled(chef(app), dim));
    if agents > 0 {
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
    let deciding = app.chef_deciding();
    if deciding > 0 {
        spans.push(sep());
        spans.push(Span::styled(format!("Chef deciding {deciding}"), dim));
    }
    Line::from(spans)
}

/// What opens the CLIs screen.
pub(crate) const CLIS_LABEL: &str = "CLIs ›  ";

/// `◉claude 75%   chatgpt 30%  `: each pool's most used window (`◉` Chef's pool), for
/// the bottom line;
/// a click shows them all. Empty before the first reading.
#[must_use]
pub fn quota_summary(app: &App) -> String {
    let parts: Vec<String> = app
        .quota
        .iter()
        .flat_map(|q| q.pools.iter())
        .filter_map(|p| {
            let used = p
                .state
                .windows
                .iter()
                .map(|w| w.utilization)
                .fold(None, |m: Option<f64>, u| Some(m.map_or(u, |m| m.max(u))))?;
            // Chef's own pool is marked, as Chef is on the line beside it.
            let chef =
                app.chef.as_ref().and_then(|c| c.pool.as_deref()) == Some(p.state.pool.as_str());
            Some(format!(
                "{}{} {:.0}%",
                if chef { "◉" } else { "" },
                p.state.pool,
                used * 100.0
            ))
        })
        .collect();
    let look = match app.clis_needing_a_look() {
        0 => String::new(),
        1 => "1 CLI needs a look   ".to_owned(),
        n => format!("{n} CLIs need a look   "),
    };
    // Named, so the way to the CLIs screen is seen and not guessed (#592).
    format!("{CLIS_LABEL}{look}{}  ", parts.join("   "))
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
