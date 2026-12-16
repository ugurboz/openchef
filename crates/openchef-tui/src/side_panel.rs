//! The right column (R6.7b, D-045): the quota, the task list and the stage tree,
//! drawn from what [`crate::side`] computes.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::App;
use crate::view::{dim, title};

/// The right column: the tasks for now; R6.7b adds the quota and the stage tree.
pub(crate) fn right_column(app: &App, f: &mut Frame<'_>, area: Rect) {
    let block = Block::new().borders(Borders::LEFT).border_style(dim());
    let inner = block.inner(area);
    f.render_widget(block, area);
    let mut quota = vec![title("Quota", false)];
    match &app.quota {
        Some(q) if !q.pools.is_empty() => {
            for p in &q.pools {
                let chef = app
                    .chef
                    .as_ref()
                    .and_then(|c| c.pool.as_deref())
                    .is_some_and(|pool| pool == p.state.pool);
                quota.extend(crate::side::quota_lines(p, app.now, chef));
            }
        }
        Some(q) if q.probes.is_empty() => {
            quota.push(Line::styled(" no pools observed yet", dim()));
        }
        Some(_) => quota.push(Line::styled(" probing…", dim())),
        None => quota.push(Line::styled(" reading…", dim())),
    }
    let staged = stage_task(app);
    let tree = staged.map_or_else(Vec::new, |d| {
        let pulse = !app.agents().is_empty() && app.ticks % 2 == 1;
        let mut lines = vec![title(&format!("Stage tree · {}", d.task.id), false)];
        lines.extend(crate::side::stage_lines(d, pulse));
        lines
    });
    let rows = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let [quota_area, gap, tasks_area, tree_area] = Layout::vertical([
        Constraint::Length(rows(quota.len())),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(rows(tree.len())),
    ])
    .areas(inner);
    let _ = gap; // an empty line between the sections
    f.render_widget(Paragraph::new(quota), quota_area);
    crate::task_list::list(app, f, tasks_area);
    f.render_widget(Paragraph::new(tree), tree_area);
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
