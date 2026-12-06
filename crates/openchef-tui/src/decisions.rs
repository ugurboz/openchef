//! The opened task's Chef tab (R7.C4, D-046): what Chef did to the task and why,
//! oldest first, from `TaskDetail.chef`.

use openchef_api::TaskDetail;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// One line per action: `HH:MM  tool  agent  what and why`.
#[must_use]
pub fn lines(d: &TaskDetail) -> Vec<Line<'static>> {
    if d.chef.is_empty() {
        return vec![Line::styled(
            "Chef has not acted on this task",
            Style::new().fg(Color::DarkGray),
        )];
    }
    d.chef
        .iter()
        .map(|a| {
            // RFC 3339: the time of day sits at 11..16.
            let at = a.at.get(11..16).unwrap_or(&a.at);
            Line::from(vec![
                Span::styled(format!("{at}  "), Style::new().fg(Color::DarkGray)),
                Span::styled(
                    format!("{:<12}", a.tool),
                    Style::new()
                        .fg(crate::view::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{}  ", a.agent), Style::new().fg(Color::DarkGray)),
                Span::raw(a.message.clone()),
            ])
        })
        .collect()
}
