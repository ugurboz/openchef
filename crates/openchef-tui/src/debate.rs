//! The debate view (R6.4, §12.2): a task's findings by phase and round, who raised
//! them and how they were resolved.

use openchef_api::{AttemptWire, FindingWire, TaskDetail};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::transcript::first_line;

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// Who raised findings of an attempt: `gpt (chatgpt-plus)`.
fn raised_by(attempts: &[AttemptWire], attempt: Option<i64>) -> String {
    attempt
        .and_then(|id| attempts.iter().find(|a| a.id == id))
        .map_or_else(
            || "verification".to_owned(),
            |a| format!("{} ({})", a.agent, a.pool),
        )
}

/// How a finding ended, styled.
fn outcome(f: &FindingWire) -> Span<'static> {
    let note = f
        .note
        .as_deref()
        .filter(|n| !n.is_empty())
        .map_or_else(String::new, |n| format!(": {}", first_line(n, 80)));
    match f.status.as_str() {
        "open" => Span::styled(
            "open",
            Style::new()
                .fg(crate::view::WARN)
                .add_modifier(Modifier::BOLD),
        ),
        "fixed" => Span::styled("fixed", Style::new().fg(Color::Green)),
        "disputed" => Span::styled(format!("disputed{note}"), Style::new().fg(Color::Magenta)),
        "dismissed" => Span::styled(format!("dismissed{note}"), dim()),
        other => Span::styled(other.to_owned(), dim()),
    }
}

fn place(f: &FindingWire) -> String {
    match (&f.file, f.line, &f.contract) {
        (Some(file), Some(line), _) => format!("{file}:{line}"),
        (Some(file), None, _) => file.clone(),
        (None, _, Some(c)) => c.clone(),
        (None, _, None) => "unlocated".to_owned(),
    }
}

/// One phase's findings, round by round.
fn section(
    out: &mut Vec<Line<'static>>,
    title: String,
    findings: &[&FindingWire],
    attempts: &[AttemptWire],
) {
    if findings.is_empty() {
        return;
    }
    out.push(Line::styled(
        title,
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ));
    let mut rounds: Vec<u32> = findings.iter().map(|f| f.round).collect();
    rounds.dedup();
    for round in rounds {
        let in_round: Vec<&&FindingWire> = findings.iter().filter(|f| f.round == round).collect();
        let mut by: Vec<String> = in_round
            .iter()
            .map(|f| raised_by(attempts, f.attempt))
            .collect();
        by.dedup();
        out.push(Line::styled(
            format!("  round {round} · {}", by.join(", ")),
            dim(),
        ));
        for f in in_round {
            out.push(Line::from(vec![
                Span::raw(format!("    {} ", f.id)),
                Span::styled(
                    format!("[{}] ", f.severity),
                    match f.severity.as_str() {
                        "blocker" => Style::new().fg(Color::Red),
                        "major" => Style::new().fg(crate::view::WARN),
                        _ => dim(),
                    },
                ),
                Span::styled(format!("{}  ", place(f)), dim()),
                Span::raw(format!("{}  → ", first_line(&f.claim, 90))),
                outcome(f),
            ]));
        }
    }
    out.push(Line::raw(""));
}

/// The debate of `d`: the plan council, each step's review, the integration audit.
#[must_use]
pub fn lines(d: &TaskDetail) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    if d.debate_turns > 0 {
        out.push(Line::styled(
            format!("debate turns {} of {}", d.debate_turns, d.debate_budget),
            dim(),
        ));
        out.push(Line::raw(""));
    }
    let of = |step: u32, phase: &str| -> Vec<&FindingWire> {
        d.findings
            .iter()
            .filter(|f| f.step == step && f.phase() == phase)
            .collect()
    };
    section(
        &mut out,
        "Plan council".into(),
        &of(0, "council"),
        &d.attempts,
    );
    for s in &d.steps {
        section(
            &mut out,
            format!("Step {} · {} · review", s.index, s.title),
            &of(s.index, "review"),
            &d.attempts,
        );
    }
    section(
        &mut out,
        "Integration audit".into(),
        &of(0, "audit"),
        &d.attempts,
    );
    if d.findings.is_empty() {
        out.push(Line::styled(
            "no findings yet: the debate follows importance (low has none)",
            dim(),
        ));
    }
    out
}
