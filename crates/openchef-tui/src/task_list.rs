//! The task list in the right column: one row per task, the selected one marked.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};

use crate::app::{App, Focus};
use crate::transcript::first_line;
use crate::view::{dim, status_icon, status_style, title};

/// A folder's own name.
fn project(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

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
    // The narrow column is for names; a list as wide as the screen has room for ids.
    let ids = width >= 60;
    let here = std::path::Path::new(&app.cwd);
    let items: Vec<ListItem<'_>> = app
        .tasks
        .iter()
        .map(|t| {
            // The list holds every project's tasks: another project's says which.
            let place = Some(project(&t.repo))
                .filter(|p| !app.cwd.is_empty() && !p.is_empty() && !here.starts_with(&t.repo))
                .map_or_else(String::new, |p| format!(" · {}", first_line(p, 12)));
            let id = if ids {
                format!("{} ", t.id)
            } else {
                String::new()
            };
            let used = 3 + id.chars().count() + place.chars().count();
            let mut lines = vec![Line::from(vec![
                Span::styled(
                    format!(" {} ", status_icon(&t.status)),
                    status_style(&t.status),
                ),
                Span::styled(id, dim()),
                Span::raw(first_line(&t.prompt, width.saturating_sub(used).max(8))),
                Span::styled(place, dim()),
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
    let heights: Vec<usize> = items.iter().map(ListItem::height).collect();
    f.render_stateful_widget(
        List::new(items).highlight_style(highlight),
        rest,
        &mut state,
    );
    // Each shown task clicks open, over all its rows.
    let mut y = rest.y;
    for (i, h) in heights.iter().enumerate().skip(state.offset()) {
        if y >= rest.bottom() {
            break;
        }
        let high = u16::try_from(*h).unwrap_or(u16::MAX).min(rest.bottom() - y);
        app.hits.borrow_mut().push((
            Rect::new(rest.x, y, rest.width, high),
            crate::click::Target::Task(i),
        ));
        y += high;
    }
}
