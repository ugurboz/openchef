//! The right column (R6.7b, D-045, 2026-12-18): the stage tree and the active work,
//! drawn from what [`crate::side`] computes.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::App;
use crate::transcript::first_line;
use crate::view::{ACCENT, dim, status_icon, status_style, title};

/// The right column (2026-12-18): the stage tree of the work on screen, then the
/// active tasks, those that need the user first. Finished work of other
/// conversations stays under Work; the quota is on the bottom line.
pub(crate) fn right_column(app: &App, f: &mut Frame<'_>, area: Rect) {
    let block = Block::new().borders(Borders::LEFT).border_style(dim());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let tree = stage_task(app).map_or_else(Vec::new, |d| {
        let pulse = !app.agents().is_empty() && app.ticks % 2 == 1;
        let mut lines = vec![Line::raw("")];
        lines.extend(crate::side::stage_lines(d, pulse));
        lines.push(Line::raw(""));
        lines
    });
    let rows = u16::try_from(tree.len())
        .unwrap_or(u16::MAX)
        .min(inner.height);
    let [tree_area, active_area] =
        Layout::vertical([Constraint::Length(rows), Constraint::Min(0)]).areas(inner);
    f.render_widget(Paragraph::new(tree), tree_area);
    // Work chosen (the list has the keys): every task, to pick from.
    if app.focus == crate::app::Focus::List && !app.work {
        crate::task_list::list(app, f, active_area);
    } else {
        active(app, f, active_area);
    }
}

/// The tasks of this conversation and every unfinished one, those that wait for the
/// user first; each row opens its task.
fn active(app: &App, f: &mut Frame<'_>, area: Rect) {
    use crate::click::{Section, Target};
    let mut shown: Vec<(usize, &openchef_api::TaskWire)> = app
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            !openchef_api::finished(&t.status)
                || (app.chat.id.is_some() && t.conversation == app.chat.id)
        })
        .collect();
    shown.sort_by_key(|(_, t)| {
        !matches!(t.status.as_str(), "awaiting_approval" | "needs_attention")
    });
    let width = usize::from(area.width.saturating_sub(4));
    let mut y = area.y;
    let mut put = |lines: Vec<Line<'static>>, target: Option<Target>| {
        let high = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let room = area.bottom().saturating_sub(y);
        if room == 0 {
            return;
        }
        let at = Rect::new(area.x, y, area.width, high.min(room));
        if let Some(t) = target {
            app.hits.borrow_mut().push((at, t));
        }
        f.render_widget(Paragraph::new(lines), at);
        y = y.saturating_add(high);
    };
    if shown.is_empty() {
        put(vec![title("Active", false)], None);
        put(vec![Line::styled(" nothing running", dim())], None);
        put(
            vec![Line::styled(" All work ›", Style::new().fg(ACCENT))],
            Some(Target::Section(Section::Work)),
        );
        return;
    }
    put(vec![title("Active", true), Line::raw("")], None);
    for (i, t) in shown {
        let mut lines = vec![Line::from(vec![
            Span::styled(
                format!(" {} ", status_icon(&t.status)),
                status_style(&t.status),
            ),
            Span::styled(
                first_line(&t.prompt, width),
                Style::new().add_modifier(Modifier::BOLD),
            ),
        ])];
        lines.extend(crate::side::task_lines(t, app.details.get(&t.id), app.now));
        lines.push(Line::raw(""));
        put(lines, Some(Target::Task(i)));
    }
}

/// The task whose stage tree shows: the opened one while it is on screen or still
/// works, else the newest the centre follows. A finished task the user left must not
/// stand for the work that runs now.
fn stage_task(app: &App) -> Option<&openchef_api::TaskDetail> {
    if let Some(d) = app.opened.as_ref().and_then(|o| o.detail.as_ref())
        && (app.focus == crate::app::Focus::Task
            || app.chat.messages.is_empty()
            || !openchef_api::finished(&d.task.status))
    {
        return Some(d);
    }
    app.tasks.iter().find_map(|t| app.details.get(&t.id))
}
