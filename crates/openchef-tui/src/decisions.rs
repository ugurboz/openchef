//! The opened task's Chef tab (R7.C4, D-046): what Chef did to the task and why,
//! oldest first, from `TaskDetail.chef`.

use openchef_api::TaskDetail;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// One line per action: `HH:MM  tool  agent  what and why`, on the user's clock.
#[must_use]
pub fn lines(d: &TaskDetail, offset: time::UtcOffset) -> Vec<Line<'static>> {
    if d.chef.is_empty() {
        return vec![Line::styled(
            "Chef has not acted on this task",
            Style::new().fg(Color::DarkGray),
        )];
    }
    d.chef
        .iter()
        .map(|a| {
            let at = local_time(&a.at, offset);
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

/// An RFC 3339 time as `HH:MM` at `offset`; text that does not parse stays as it came.
fn local_time(rfc3339: &str, offset: time::UtcOffset) -> String {
    time::OffsetDateTime::parse(rfc3339, &time::format_description::well_known::Rfc3339)
        .ok()
        .and_then(|t| {
            t.to_offset(offset)
                .format(time::macros::format_description!("[hour]:[minute]"))
                .ok()
        })
        .unwrap_or_else(|| rfc3339.to_owned())
}

#[cfg(test)]
mod tests {
    #[test]
    fn decision_times_are_local() {
        let tr = time::UtcOffset::from_hms(3, 0, 0).unwrap();
        assert_eq!(super::local_time("2026-12-16T10:34:26.7Z", tr), "13:34");
        assert_eq!(super::local_time("not a time", tr), "not a time");
    }
}
