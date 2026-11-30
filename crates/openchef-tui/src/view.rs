//! Drawing the state (D-043): a pure function of [`App`], so every screen is a
//! `TestBackend` snapshot.

use std::fmt::Write as _;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};

use crate::app::{App, Focus, Link};
use crate::transcript::first_line;

/// Below this width only one pane shows.
pub const WIDE: u16 = 80;
/// The task list's width when both panes show.
const LIST_WIDTH: u16 = 36;

fn status_style(status: &str) -> Style {
    match status {
        "running" | "planning" | "reviewing" => Style::new().fg(Color::Cyan),
        "done" => Style::new().fg(Color::Green),
        "awaiting_approval" | "waiting_quota" => Style::new().fg(Color::Yellow),
        "needs_attention" | "failed" => Style::new().fg(Color::Red),
        _ => Style::new().fg(Color::DarkGray),
    }
}

fn status_icon(status: &str) -> &'static str {
    match status {
        "running" | "planning" | "reviewing" => "◆",
        "done" => "✔",
        "awaiting_approval" | "waiting_quota" => "⏸",
        "needs_attention" => "!",
        "failed" | "cancelled" => "✖",
        _ => "·",
    }
}

fn pane(title: &str, focused: bool) -> Block<'static> {
    let style = if focused {
        Style::new().fg(Color::Cyan)
    } else {
        Style::new().fg(Color::DarkGray)
    };
    Block::new()
        .borders(Borders::ALL)
        .border_style(style)
        .title(format!(" {title} "))
}

/// Draws `app`.
pub fn view(app: &App, f: &mut Frame<'_>) {
    let banner = match &app.link {
        Link::Up => None,
        Link::Connecting => Some(("connecting to the daemon…".to_owned(), Color::Yellow)),
        Link::Down(why) => Some((
            format!("daemon unreachable: {}; retrying", first_line(why, 100)),
            Color::Red,
        )),
    };
    let [top, main, prompt, bottom] = Layout::vertical([
        Constraint::Length(u16::from(banner.is_some())),
        Constraint::Min(1),
        Constraint::Length(3),
        Constraint::Length(1),
    ])
    .areas(f.area());
    if let Some((text, color)) = banner {
        f.render_widget(
            Paragraph::new(text).style(Style::new().fg(Color::Black).bg(color)),
            top,
        );
    }
    if main.width >= WIDE {
        let [left, right] =
            Layout::horizontal([Constraint::Length(LIST_WIDTH), Constraint::Min(1)]).areas(main);
        list(app, f, left);
        task(app, f, right);
    } else if app.focus == Focus::Task && app.opened.is_some() {
        task(app, f, main);
    } else {
        list(app, f, main);
    }
    input(app, f, prompt);
    status_bar(app, f, bottom);
    if let Some(p) = &app.popup {
        popup(p, f, main);
    }
    if let Some(m) = &app.modal {
        modal(app, m, f, main);
    }
}

/// The focused box: a waiting request, or a plan awaiting approval.
fn modal(app: &App, m: &crate::app::Modal, frame: &mut Frame<'_>, area: Rect) {
    use crate::app::Modal;
    let (title, lines) = match m {
        Modal::Approvals { index, answer } => {
            let Some(a) = app.approvals.get(*index) else {
                return;
            };
            let question = a.kind == openchef_core::ApprovalKind::Question;
            let keys = if question {
                "1-9 choose · type an answer · enter send"
            } else {
                "y allow · n deny"
            };
            let mut lines = crate::approving::request_lines(a);
            if question {
                lines.push(format!("› {}", answer.text()));
            }
            (
                format!(
                    "request {} of {} — {keys} · tab next · esc close",
                    index + 1,
                    app.approvals.len()
                ),
                lines,
            )
        }
        Modal::Plan { plan, scroll, .. } => {
            let lines = plan.as_ref().map_or_else(
                || vec!["loading the plan…".to_owned()],
                |p| crate::approving::plan_lines(p),
            );
            let shown = lines.into_iter().skip(*scroll).collect();
            (
                "plan — y approve · x reject · e edit · ↑↓ scroll · esc close".to_owned(),
                shown,
            )
        }
    };
    let width = lines
        .iter()
        .map(|l| l.chars().count())
        .chain([title.chars().count()])
        .max()
        .unwrap_or(0)
        .saturating_add(6);
    let wide = u16::try_from(width).unwrap_or(u16::MAX).min(area.width);
    let high = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let r = Rect::new(
        area.x + (area.width - wide) / 2,
        area.y + (area.height - high) / 2,
        wide,
        high,
    );
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(Color::Yellow))
        .title(format!(" {title} "));
    let body: Vec<Line<'_>> = lines.iter().map(|l| Line::raw(format!(" {l}"))).collect();
    frame.render_widget(Clear, r);
    frame.render_widget(Paragraph::new(body).block(block), r);
}

/// The input line, with matching slash commands above it while one is typed.
fn input(app: &App, f: &mut Frame<'_>, area: Rect) {
    let focused = app.focus == Focus::Input;
    let block = pane("request", focused);
    let inner = block.inner(area);
    let text = app.input.text();
    let line = if text.is_empty() && !focused {
        Line::styled(
            "press / for commands or i to type a request",
            Style::new().fg(Color::DarkGray),
        )
    } else {
        Line::from(vec![
            Span::styled("› ", Style::new().fg(Color::Cyan)),
            Span::raw(text.to_owned()),
        ])
    };
    f.render_widget(Paragraph::new(line).block(block), area);
    if focused {
        let x = inner.x + 2 + u16::try_from(app.input.cursor()).unwrap_or(u16::MAX);
        f.set_cursor_position((x.min(inner.right().saturating_sub(1)), inner.y));
        let hints = crate::input::completions(text);
        if !hints.is_empty() {
            let rows = u16::try_from(hints.len()).unwrap_or(u16::MAX).min(area.y);
            let above = Rect::new(area.x, area.y - rows, area.width, rows);
            let lines: Vec<Line<'_>> = hints
                .iter()
                .map(|(name, arg, what)| {
                    Line::from(vec![
                        Span::styled(format!(" {name:<13}"), Style::new().fg(Color::Cyan)),
                        Span::raw(format!("{:<32}", first_line(arg, 32))),
                        Span::styled(format!("  {what}"), Style::new().fg(Color::DarkGray)),
                    ])
                })
                .collect();
            f.render_widget(Clear, above);
            f.render_widget(Paragraph::new(lines), above);
        }
    }
}

/// A box over the panes, centred.
fn popup(p: &crate::app::Popup, frame: &mut Frame<'_>, area: Rect) {
    let width = p
        .lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0)
        .saturating_add(4);
    let wide = u16::try_from(width).unwrap_or(u16::MAX).min(area.width);
    let high = u16::try_from(p.lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let r = Rect::new(
        area.x + (area.width - wide) / 2,
        area.y + (area.height - high) / 2,
        wide,
        high,
    );
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(Color::Cyan))
        .title(format!(" {} — any key closes ", p.title));
    let lines: Vec<Line<'_>> = p.lines.iter().map(|l| Line::raw(format!(" {l}"))).collect();
    frame.render_widget(Clear, r);
    frame.render_widget(Paragraph::new(lines).block(block), r);
}

fn list(app: &App, f: &mut Frame<'_>, area: Rect) {
    let block = pane("tasks", app.focus == Focus::List);
    if app.tasks.is_empty() {
        let hint = Paragraph::new(vec![
            Line::styled("no tasks yet", Style::new().fg(Color::DarkGray)),
            Line::styled(
                "start one: openchef pipeline \"…\"",
                Style::new().fg(Color::DarkGray),
            ),
        ])
        .block(block);
        f.render_widget(hint, area);
        return;
    }
    let width = usize::from(area.width.saturating_sub(4));
    let items: Vec<ListItem<'_>> = app
        .tasks
        .iter()
        .map(|t| {
            let title = first_line(&t.prompt, width.saturating_sub(13).max(8));
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{} ", status_icon(&t.status)),
                    status_style(&t.status),
                ),
                Span::styled(format!("{} ", t.id), Style::new().fg(Color::DarkGray)),
                Span::raw(title),
            ]))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(app.selected));
    let highlight = if app.focus == Focus::List {
        Style::new().add_modifier(Modifier::REVERSED)
    } else {
        Style::new().add_modifier(Modifier::BOLD)
    };
    f.render_stateful_widget(
        List::new(items).block(block).highlight_style(highlight),
        area,
        &mut state,
    );
}

fn task(app: &App, f: &mut Frame<'_>, area: Rect) {
    let focused = app.focus == Focus::Task;
    let Some(o) = &app.opened else {
        let hint = Paragraph::new(Line::styled(
            "select a task and press Enter",
            Style::new().fg(Color::DarkGray),
        ))
        .block(pane("task", focused));
        f.render_widget(hint, area);
        return;
    };
    let title = if o.debate {
        format!("task {} · debate", o.id)
    } else {
        format!("task {}", o.id)
    };
    let block = pane(&title, focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let header = header(app, &o.id);
    let rows = u16::try_from(header.len()).unwrap_or(u16::MAX);
    let [head, stream] =
        Layout::vertical([Constraint::Length(rows), Constraint::Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(header), head);
    let debate;
    let lines: &[Line<'static>] = if o.debate {
        debate = o
            .detail
            .as_ref()
            .map_or_else(Vec::new, crate::debate::lines);
        &debate
    } else {
        o.transcript.lines()
    };
    let height = usize::from(stream.height);
    // `back` counts from the end; scrolled all the way back, the first page shows.
    let end = lines
        .len()
        .saturating_sub(o.back.min(lines.len()))
        .max(height.min(lines.len()));
    let start = end.saturating_sub(height);
    let shown: Vec<Line<'_>> = if lines.is_empty() {
        vec![Line::styled(
            "waiting for events…",
            Style::new().fg(Color::DarkGray),
        )]
    } else {
        lines[start..end].to_vec()
    };
    f.render_widget(Paragraph::new(shown), stream);
    if !o.debate
        && let Some(d) = &o.detail
    {
        progress(d, f, stream);
    }
}

/// The progress tree in the stream's bottom-right corner, when there is room.
fn progress(d: &openchef_api::TaskDetail, f: &mut Frame<'_>, area: Rect) {
    let lines = crate::progress::tree(d);
    let high = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let wide = crate::progress::WIDTH;
    if area.height < high + 2 || area.width < wide * 2 {
        return;
    }
    let r = Rect::new(area.right() - wide, area.bottom() - high, wide, high);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(Color::DarkGray))
        .title(" progress ");
    f.render_widget(Clear, r);
    f.render_widget(Paragraph::new(lines).block(block), r);
}

/// The opened task's status, kind and mode, branch and debate spending.
fn header(app: &App, id: &str) -> Vec<Line<'static>> {
    let Some(d) = app.opened.as_ref().and_then(|o| o.detail.as_ref()) else {
        return vec![Line::raw(""), Line::raw(""), Line::raw("")];
    };
    let t = &d.task;
    let mut kind = t.kind.clone();
    if t.mode != "isolated" {
        let _w = write!(kind, ", {}", t.mode);
    }
    if t.importance != "normal" {
        let _w = write!(kind, ", {} importance", t.importance);
    }
    let mut status = vec![
        Span::styled(
            format!("{} {}", status_icon(&t.status), t.status),
            status_style(&t.status),
        ),
        Span::styled(format!("  {kind}"), Style::new().fg(Color::DarkGray)),
    ];
    if let Some(reason) = t.reason.as_deref().filter(|r| !r.is_empty()) {
        status.push(Span::raw(format!("  {}", first_line(reason, 80))));
    }
    let mut second = vec![Span::styled(
        t.branch.clone().unwrap_or_else(|| format!("openchef/{id}")),
        Style::new().fg(Color::DarkGray),
    )];
    if t.status == "awaiting_approval" {
        second.insert(
            0,
            Span::styled(
                "press p to review the plan  ",
                Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
            ),
        );
    }
    let verified = d.steps.iter().filter(|s| s.status == "verified").count();
    if !d.steps.is_empty() {
        second.push(Span::raw(format!("  steps {verified}/{}", d.steps.len())));
    }
    if d.debate_turns > 0 {
        second.push(Span::raw(format!(
            "  debate {}/{}",
            d.debate_turns, d.debate_budget
        )));
    }
    vec![
        Line::from(status),
        Line::from(second),
        Line::styled(
            first_line(&t.prompt, 200),
            Style::new().add_modifier(Modifier::ITALIC),
        ),
    ]
}

fn status_bar(app: &App, f: &mut Frame<'_>, area: Rect) {
    let keys = match app.focus {
        Focus::List => "↑↓ select  enter open  / command  i request  q quit",
        Focus::Task => "↑↓ scroll  pgup/pgdn  d debate  esc tasks  / command",
        Focus::Input => "enter submit  ↑↓ history  tab complete  esc back",
    };
    let options = app.options_summary();
    let keys = if options.is_empty() {
        keys.to_owned()
    } else {
        format!("{keys}   new tasks: {options}")
    };
    let waiting = (!app.approvals.is_empty()).then(|| {
        Span::styled(
            format!("⚠ {} waiting · a  ", app.approvals.len()),
            Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
        )
    });
    let line = match &app.notice {
        Some(n) => Line::from(vec![
            Span::styled(first_line(n, 100), Style::new().fg(Color::Yellow)),
            Span::styled(format!("   {keys}"), Style::new().fg(Color::DarkGray)),
        ]),
        None => Line::styled(keys, Style::new().fg(Color::DarkGray)),
    };
    let line = match waiting {
        Some(w) => {
            let mut spans = vec![w];
            spans.extend(line.spans);
            Line::from(spans)
        }
        None => line,
    };
    f.render_widget(Paragraph::new(line), area);
}
