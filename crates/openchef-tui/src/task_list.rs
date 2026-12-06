//! The task list in the right column: one row per task, the selected one marked.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

use crate::app::{App, Focus};
use crate::transcript::first_line;
use crate::view::{dim, status_icon, status_style, title};

pub(crate) fn list(app: &App, f: &mut Frame<'_>, area: Rect) {
    let [head, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    let mut heading = title("Tasks", app.focus == Focus::List);
    let waiting = app.waiting_for_user().count();
    if waiting > 0 {
        heading.spans.push(Span::styled(
            format!("  ⚠ {waiting} waiting · /approvals"),
            Style::new().fg(Color::Yellow),
        ));
    }
    f.render_widget(Paragraph::new(heading), head);
    if app.tasks.is_empty() {
        let hint = Paragraph::new(vec![
            Line::styled(" no tasks yet", dim()),
            Line::styled(" tell Chef below to start one", dim()),
        ]);
        f.render_widget(hint, rest);
        return;
    }
    let width = usize::from(area.width.saturating_sub(2));
    let items: Vec<ListItem<'_>> = app
        .tasks
        .iter()
        .map(|t| {
            let title = first_line(&t.prompt, width.saturating_sub(14).max(8));
            let mut lines = vec![Line::from(vec![
                Span::styled(
                    format!(" {} ", status_icon(&t.status)),
                    status_style(&t.status),
                ),
                Span::styled(format!("{} ", t.id), dim()),
                Span::raw(title),
            ])];
            lines.extend(crate::side::task_lines(t, app.details.get(&t.id), app.now));
            ListItem::new(lines)
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(app.selected));
    let highlight = if app.focus == Focus::List {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    f.render_stateful_widget(
        List::new(items).highlight_style(highlight),
        rest,
        &mut state,
    );
}
