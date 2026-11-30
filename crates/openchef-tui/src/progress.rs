//! The progress tree (R6.5, roadmap R6): a small widget in the task pane's corner. The
//! tree grows upward through the phases (plan → implement → review → audit → done);
//! each agent session of the task is a leaf on its phase, coloured by its state.

use openchef_api::{AttemptWire, TaskDetail};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Leaves shown at most (the newest).
pub const MAX_LEAVES: usize = 8;
/// The widget's width, border included.
pub const WIDTH: u16 = 24;

/// The phases, bottom first.
const PHASES: [(&str, &str); 5] = [
    ("plan", "◆"),
    ("implement", "▸"),
    ("review", "◇"),
    ("audit", "◈"),
    ("done", "✔"),
];

/// The phase an attempt belongs to.
fn phase(a: &AttemptWire) -> &'static str {
    match a.role.as_str() {
        "plan" | "council" => "plan",
        "review" | "arbiter" => "review",
        "audit" => "audit",
        _ => "implement",
    }
}

/// A leaf's colour: working, done, failed, waiting for quota, or idle.
fn leaf(a: &AttemptWire, waiting: bool) -> Style {
    let color = match a.status.as_str() {
        "running" if waiting => Color::Yellow,
        "running" => Color::Cyan,
        "succeeded" => Color::Green,
        "failed_over" => Color::Yellow,
        "failed" | "interrupted" | "cancelled" => Color::Red,
        _ => Color::DarkGray,
    };
    Style::new().fg(color)
}

/// The tree's lines, top first (so `done` is on top and `plan` at the bottom).
#[must_use]
pub fn tree(d: &TaskDetail) -> Vec<Line<'static>> {
    let waiting = d.task.status == "waiting_quota";
    let newest: Vec<&AttemptWire> = {
        let skip = d.attempts.len().saturating_sub(MAX_LEAVES);
        d.attempts.iter().skip(skip).collect()
    };
    let reached = |p: &str| {
        if p == "done" {
            d.task.status == "done"
        } else {
            d.attempts.iter().any(|a| phase(a) == p)
        }
    };
    let current = PHASES
        .iter()
        .rev()
        .find(|(p, _)| reached(p))
        .map_or("", |(p, _)| *p);
    let mut out = Vec::new();
    for (i, (name, glyph)) in PHASES.iter().enumerate().rev() {
        let style = if *name == current {
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else if reached(name) {
            Style::new()
        } else {
            Style::new().fg(Color::DarkGray)
        };
        let mut spans = vec![Span::styled(format!("{glyph} {name:<9} "), style)];
        spans.extend(
            newest
                .iter()
                .filter(|a| phase(a) == *name)
                .map(|a| Span::styled("●", leaf(a, waiting))),
        );
        out.push(Line::from(spans));
        if i > 0 {
            out.push(Line::styled("│", Style::new().fg(Color::DarkGray)));
        }
    }
    out
}
