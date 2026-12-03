//! The report view (§21.4): what a task did, as `openchef report` prints it, in the
//! task pane.

use openchef_api::Report;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;

/// The report's lines: the task line and each section's name in bold.
#[must_use]
pub fn lines(r: &Report) -> Vec<Line<'static>> {
    let bold = Style::new().add_modifier(Modifier::BOLD);
    // The task line is the first; a section's name follows the blank line before it.
    let mut heading = true;
    r.lines()
        .into_iter()
        .map(|l| {
            let blank = l.is_empty();
            let line = if heading && !blank {
                Line::styled(l, bold)
            } else {
                Line::raw(l)
            };
            heading = blank;
            line
        })
        .collect()
}
