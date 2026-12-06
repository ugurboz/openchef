//! Drawing the state (D-043): a pure function of [`App`], so every screen is a
//! `TestBackend` snapshot.

use std::fmt::Write as _;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph};

use openchef_config::Layout as LayoutKind;

use crate::agents::Agent;
use crate::app::{App, Focus, Link};
use crate::transcript::first_line;

/// Below this width the right column hides (D-045); `ctrl+b` brings it back.
pub const WIDE: u16 = 100;
/// The right column's width.
const SIDE_WIDTH: u16 = 36;
/// A grid cell narrower or shorter than this does not fit; the centre shows tabs.
const CELL_MIN_WIDTH: u16 = 40;
const CELL_MIN_HEIGHT: u16 = 6;
/// The list layout's agent list width.
const AGENT_LIST_WIDTH: u16 = 24;

/// The one accent (D-045): Claude orange, as a 256-colour index terminals agree on.
pub const ACCENT: Color = Color::Indexed(173);
const DIM: Color = Color::DarkGray;

fn dim() -> Style {
    Style::new().fg(DIM)
}

fn status_style(status: &str) -> Style {
    match status {
        "running" | "planning" | "reviewing" => Style::new().fg(ACCENT),
        "done" => Style::new().fg(Color::Green),
        "awaiting_approval" | "waiting_quota" => Style::new().fg(Color::Yellow),
        "needs_attention" | "failed" => Style::new().fg(Color::Red),
        _ => dim(),
    }
}

fn status_icon(status: &str) -> &'static str {
    match status {
        "running" | "planning" | "reviewing" => "●",
        "done" => "✓",
        "awaiting_approval" | "waiting_quota" => "⏸",
        "needs_attention" => "!",
        "failed" | "cancelled" => "✗",
        _ => "○",
    }
}

/// A runtime's glyph and colour, as the mockup draws them.
pub(crate) fn runtime_mark(runtime: &str) -> (&'static str, Style) {
    match runtime {
        "claude" => ("✻", Style::new().fg(ACCENT)),
        "codex" => ("◆", Style::new().fg(Color::Indexed(110))),
        "agy" => ("●", Style::new().fg(Color::Indexed(108))),
        _ => ("•", dim()),
    }
}

/// A title line over a region: bold when the region has the keys.
fn title(text: &str, focused: bool) -> Line<'static> {
    let style = if focused {
        Style::new().add_modifier(Modifier::BOLD)
    } else {
        dim()
    };
    Line::styled(format!(" {text}"), style)
}

/// A horizontal rule.
fn rule(width: u16) -> Line<'static> {
    Line::styled("─".repeat(usize::from(width)), dim())
}

/// Draws `app` on `terminal` and takes the page size from the height drawn: on Windows
/// a resize event carries the console buffer's size, thousands of rows in conhost,
/// not the window's (R6.6).
///
/// # Errors
///
/// When the terminal cannot be drawn on.
pub fn draw<B: ratatui::backend::Backend>(
    terminal: &mut ratatui::Terminal<B>,
    app: &mut App,
) -> Result<(), B::Error> {
    let area = terminal.draw(|f| view(app, f))?.area;
    app.rows = area.height;
    Ok(())
}

/// Draws `app`: header, centre and right column, notice line, input between two rules,
/// key line, status line.
pub fn view(app: &App, f: &mut Frame<'_>) {
    let extra = crate::footer::extra_lines(app);
    let [top, body, notice_area, prompt, keys_area, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Length(1 + u16::try_from(extra.len()).unwrap_or(0)),
    ])
    .areas(f.area());
    header_line(app, f, top);
    let side = app.side && body.width >= WIDE;
    let centre_area = if side {
        let [centre, right] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(SIDE_WIDTH)]).areas(body);
        right_column(app, f, right);
        centre
    } else {
        body
    };
    if app.focus == Focus::List && !side {
        list(app, f, centre_area);
    } else if app.focus == Focus::Task && app.opened.is_some() {
        task(app, f, centre_area);
    } else {
        centre(app, f, centre_area);
    }
    notice(app, f, notice_area);
    input(app, f, prompt);
    f.render_widget(
        Paragraph::new(crate::footer::mode_line(app, keys_area.width)),
        keys_area,
    );
    let mut status = vec![crate::footer::status_line(app)];
    status.extend(extra);
    f.render_widget(Paragraph::new(status), bottom);
    if let Some(p) = &app.popup {
        popup(p, f, body);
    }
    if let Some(m) = &app.modal {
        modal(app, m, f, body);
    }
    if app.no_color {
        // https://no-color.org: keep bold and reverse, drop every colour.
        for cell in &mut f.buffer_mut().content {
            cell.fg = Color::Reset;
            cell.bg = Color::Reset;
        }
    }
    app.glyphs.apply(f.buffer_mut());
}

/// `◉ OpenChef · <dir>` on the left, the daemon and the counts on the right; the
/// connection state replaces it while the daemon is not reachable.
fn header_line(app: &App, f: &mut Frame<'_>, area: Rect) {
    let banner = match &app.link {
        Link::Up => None,
        Link::Connecting => Some(("connecting to the daemon…".to_owned(), Color::Yellow)),
        Link::Down(why) => Some((
            format!("daemon unreachable: {}; retrying", first_line(why, 100)),
            Color::Red,
        )),
    };
    if let Some((text, color)) = banner {
        f.render_widget(
            Paragraph::new(text).style(Style::new().fg(Color::Black).bg(color)),
            area,
        );
        return;
    }
    let open = app.tasks.iter().filter(|t| !terminal(&t.status)).count();
    let right = format!(
        "{open} task{} · {} agent{} ",
        if open == 1 { "" } else { "s" },
        app.agents().len(),
        if app.agents().len() == 1 { "" } else { "s" }
    );
    let name = " ◉ OpenChef";
    let room =
        usize::from(area.width).saturating_sub(name.chars().count() + right.chars().count() + 6);
    let dir = short_dir(&app.cwd);
    let place = if dir.is_empty() {
        String::new()
    } else {
        format!(" · {}", first_line(&dir, room))
    };
    let pad = usize::from(area.width)
        .saturating_sub(name.chars().count() + place.chars().count() + right.chars().count() + 2);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(name, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(place, dim()),
            Span::raw(" ".repeat(pad)),
            Span::styled("● ", Style::new().fg(Color::Green)),
            Span::styled(right, dim()),
        ])),
        area,
    );
}

/// The working directory with the home directory as `~`.
fn short_dir(cwd: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && cwd.starts_with(&home) => {
            format!("~{}", &cwd[home.len()..])
        }
        _ => cwd.to_owned(),
    }
}

fn terminal(status: &str) -> bool {
    matches!(status, "done" | "failed" | "cancelled")
}

/// The right column: the tasks for now; R6.7b adds the quota and the stage tree.
fn right_column(app: &App, f: &mut Frame<'_>, area: Rect) {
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
    list(app, f, tasks_area);
    f.render_widget(Paragraph::new(tree), tree_area);
}

/// The task whose stage tree shows: the opened one, else the newest the centre follows.
fn stage_task(app: &App) -> Option<&openchef_api::TaskDetail> {
    if let Some(d) = app.opened.as_ref().and_then(|o| o.detail.as_ref()) {
        return Some(d);
    }
    app.tasks.iter().find_map(|t| app.details.get(&t.id))
}

/// How long an attempt has run: `3m12s`, `1h04m`; empty without a clock.
fn elapsed(app: &App, started: &str) -> String {
    let start =
        time::OffsetDateTime::parse(started, &time::format_description::well_known::Rfc3339);
    let (Some(now), Ok(start)) = (app.now, start) else {
        return String::new();
    };
    let secs = (now - start).whole_seconds().max(0);
    if secs >= 3_600 {
        format!("{}h{:02}m", secs / 3_600, secs % 3_600 / 60)
    } else {
        format!("{}m{:02}s", secs / 60, secs % 60)
    }
}

/// The running agents, arranged by the layout.
/// The centre: the conversation with Chef and the running agents under it, or the
/// agents' board once the user opened it from there (R7.O4).
fn centre(app: &App, f: &mut Frame<'_>, area: Rect) {
    if app.board && !app.agents().is_empty() {
        board(app, f, area);
    } else {
        conversation(app, f, area);
    }
}

/// The conversation, newest at the bottom, over one line per running agent.
fn conversation(app: &App, f: &mut Frame<'_>, area: Rect) {
    let agents = app.agents();
    if app.chat.messages.is_empty() && !app.chat.sending && agents.is_empty() {
        // Before anything is said, a task the user started or opened stays in view.
        if app.opened.is_some() {
            task(app, f, area);
        } else {
            welcome(app, f, area);
        }
        return;
    }
    let width = usize::from(area.width);
    // The strip takes at most a third of the centre; the rest says how many more run.
    let room = usize::from(area.height / 3).max(1);
    let shown = agents.len().min(room);
    let strip_rows = if agents.is_empty() { 0 } else { shown + 1 };
    let [talk, strip] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(u16::try_from(strip_rows).unwrap_or(u16::MAX)),
    ])
    .areas(area);
    let mut lines = crate::chat::lines(&app.chat, width);
    if lines.is_empty() {
        lines.push(Line::styled(
            " say something to Chef below; tab watches an agent",
            dim(),
        ));
    }
    let skip = lines.len().saturating_sub(usize::from(talk.height));
    let lines: Vec<Line<'_>> = lines.into_iter().skip(skip).collect();
    let top = talk.y
        + talk
            .height
            .saturating_sub(u16::try_from(lines.len()).unwrap_or(0));
    f.render_widget(
        Paragraph::new(lines),
        Rect::new(talk.x, top, talk.width, talk.bottom().saturating_sub(top)),
    );
    if strip_rows == 0 {
        return;
    }
    let focused = app.focus == Focus::Agents;
    let at = app.cell_index(agents.len());
    let more = agents.len() - shown;
    let title = if more > 0 {
        format!(" watching · {more} more: tab ")
    } else {
        " watching ".to_owned()
    };
    let rule = format!(
        "──{title}{}",
        "─".repeat(width.saturating_sub(title.chars().count() + 2))
    );
    let mut rows = vec![Line::styled(rule, dim())];
    // The selected agent stays in view as the arrows move past the last shown row.
    let first = at.saturating_sub(shown.saturating_sub(1));
    for (i, a) in agents.iter().enumerate().skip(first).take(shown) {
        let (glyph, style) = runtime_mark(&a.attempt.runtime);
        let selected = focused && i == at;
        let mark = if selected { "›" } else { " " };
        let text = format!(
            "{}   {}   {}",
            a.label(),
            a.place(),
            elapsed(app, &a.attempt.started_at)
        );
        let text_style = if selected {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        rows.push(Line::from(vec![
            Span::styled(mark, Style::new().fg(ACCENT)),
            Span::styled(glyph, style),
            Span::raw(" "),
            Span::styled(
                crate::transcript::first_line(&text, width.saturating_sub(4)),
                text_style,
            ),
        ]));
    }
    f.render_widget(Paragraph::new(rows), strip);
}

/// The running agents, as `/layout` arranges them (today's grid, tabs or list).
fn board(app: &App, f: &mut Frame<'_>, area: Rect) {
    let agents = app.agents();
    if agents.is_empty() {
        if app.tasks.is_empty() {
            welcome(app, f, area);
            return;
        }
        // The task the user started or opened stays in view after its agents finish.
        if app.opened.is_some() {
            task(app, f, area);
            return;
        }
        let lines = vec![
            Line::raw(""),
            Line::styled(" no agent is running", dim()),
            Line::styled(" type a request below, or open a task on the right", dim()),
        ];
        f.render_widget(Paragraph::new(lines), area);
        return;
    }
    let focused = app.focus == Focus::Agents;
    let at = app.cell_index(agents.len());
    if app.zoom {
        cell(app, &agents[at], true, focused, f, area);
        return;
    }
    match app.layout {
        LayoutKind::Grid => {
            if grid_fits(agents.len(), area) {
                grid(app, &agents, at, focused, f, area);
            } else {
                let [note, rest] =
                    Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
                f.render_widget(
                    Paragraph::new(Line::styled(
                        " the grid does not fit this terminal; showing tabs",
                        dim(),
                    )),
                    note,
                );
                tabs(app, &agents, at, focused, f, rest);
            }
        }
        LayoutKind::Tabs => tabs(app, &agents, at, focused, f, area),
        LayoutKind::List => agent_list(app, &agents, at, focused, f, area),
    }
}

/// No tasks yet: the icon, one line of welcome and three example requests, centred.
fn welcome(app: &App, f: &mut Frame<'_>, area: Rect) {
    let lit = if app.link == Link::Up {
        usize::try_from(app.ticks % 8).unwrap_or(0)
    } else {
        0
    };
    let mut lines: Vec<Line<'_>> = crate::icon::lines(lit)
        .into_iter()
        .map(|l| Line::styled(format!("{l:<13}"), Style::new().fg(ACCENT)).centered())
        .collect();
    lines.push(Line::raw(""));
    if let Some(kind) = &app.cwd_kind {
        lines.push(Line::styled(kind.clone(), Style::new().fg(Color::DarkGray)).centered());
        lines.push(Line::raw(""));
    }
    lines.push(
        Line::styled(
            "What should we build? Tell Chef below; it plans the work with you.",
            Style::new(),
        )
        .centered(),
    );
    lines.push(Line::raw(""));
    let examples = [
        "add a refund when a booking is cancelled",
        "/run fix the flaky login test",
        "/layout tabs   /quota   /help",
    ];
    let widest = examples
        .iter()
        .map(|e| e.chars().count())
        .max()
        .unwrap_or(0);
    for example in examples {
        lines.push(
            Line::from(vec![
                Span::styled("› ", Style::new().fg(ACCENT)),
                Span::styled(format!("{example:<widest$}"), dim()),
            ])
            .centered(),
        );
    }
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    let top = area.y + area.height.saturating_sub(height) / 2;
    f.render_widget(
        Paragraph::new(lines),
        Rect::new(area.x, top, area.width, height),
    );
}

/// The grid's rows: the first agent alone on top, up to three below.
fn grid_rows(count: usize) -> (usize, usize) {
    let shown = count.min(crate::agents::GRID_MAX);
    if shown <= 1 { (1, 0) } else { (1, shown - 1) }
}

/// Whether every grid cell gets at least the minimum size.
fn grid_fits(count: usize, area: Rect) -> bool {
    let (_, below) = grid_rows(count);
    let rows: u16 = if below == 0 { 1 } else { 2 };
    let height = area.height / rows;
    let columns = u16::try_from(below.max(1)).unwrap_or(u16::MAX);
    height >= CELL_MIN_HEIGHT && area.width / columns >= CELL_MIN_WIDTH
}

fn grid(app: &App, agents: &[Agent<'_>], at: usize, focused: bool, f: &mut Frame<'_>, area: Rect) {
    let (_, below) = grid_rows(agents.len());
    if below == 0 {
        cell(app, &agents[0], at == 0, focused, f, area);
        return;
    }
    let [top, between, bottom] = Layout::vertical([
        Constraint::Ratio(1, 2),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    cell(app, &agents[0], at == 0, focused, f, top);
    f.render_widget(Paragraph::new(rule(between.width)), between);
    let columns = u32::try_from(below).unwrap_or(1);
    let cells = Layout::horizontal((0..below).map(|_| Constraint::Ratio(1, columns))).split(bottom);
    for (i, r) in cells.iter().enumerate() {
        let borders = if i > 0 { Borders::LEFT } else { Borders::NONE };
        let block = Block::new().borders(borders).border_style(dim());
        let inner = block.inner(*r);
        f.render_widget(block, *r);
        cell(app, &agents[i + 1], at == i + 1, focused, f, inner);
    }
    let hidden = agents.len().saturating_sub(crate::agents::GRID_MAX);
    if hidden > 0 {
        let text = format!(" +{hidden} more · ctrl+l for tabs ");
        let width = u16::try_from(text.chars().count()).unwrap_or(area.width);
        let r = Rect::new(
            area.right().saturating_sub(width),
            area.y,
            width.min(area.width),
            1,
        );
        f.render_widget(Paragraph::new(Line::styled(text, dim())), r);
    }
}

fn tabs(app: &App, agents: &[Agent<'_>], at: usize, focused: bool, f: &mut Frame<'_>, area: Rect) {
    let [bar, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    let mut spans = Vec::new();
    for (i, a) in agents.iter().enumerate() {
        let (glyph, style) = runtime_mark(&a.attempt.runtime);
        let selected = i == at;
        let text_style = if selected {
            Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            dim()
        };
        spans.push(Span::raw(" "));
        spans.push(Span::styled(glyph, style));
        spans.push(Span::styled(format!(" {} ", a.label()), text_style));
        spans.push(Span::styled("│", dim()));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), bar);
    let block = Block::new().borders(Borders::TOP).border_style(dim());
    let inner = block.inner(rest);
    f.render_widget(block, rest);
    cell(app, &agents[at], true, focused, f, inner);
}

fn agent_list(
    app: &App,
    agents: &[Agent<'_>],
    at: usize,
    focused: bool,
    f: &mut Frame<'_>,
    area: Rect,
) {
    let [left, right] =
        Layout::horizontal([Constraint::Length(AGENT_LIST_WIDTH), Constraint::Min(1)]).areas(area);
    let width = usize::from(AGENT_LIST_WIDTH.saturating_sub(3));
    let mut lines = Vec::new();
    for (i, a) in agents.iter().enumerate() {
        let (glyph, style) = runtime_mark(&a.attempt.runtime);
        let selected = i == at;
        let name = if selected {
            Style::new().add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        lines.push(Line::from(vec![
            Span::styled(if selected { "›" } else { " " }, Style::new().fg(ACCENT)),
            Span::styled(glyph, style),
            Span::styled(format!(" {}", first_line(&a.label(), width)), name),
        ]));
        lines.push(Line::styled(
            format!("   {}", first_line(&a.place(), width)),
            dim(),
        ));
    }
    f.render_widget(Paragraph::new(lines), left);
    let block = Block::new().borders(Borders::LEFT).border_style(dim());
    let inner = block.inner(right);
    f.render_widget(block, right);
    cell(app, &agents[at], true, focused, f, inner);
}

/// One agent: `glyph runtime · model   task › step › role`, then its latest events.
fn cell(app: &App, a: &Agent<'_>, selected: bool, focused: bool, f: &mut Frame<'_>, area: Rect) {
    let since = &elapsed(app, &a.attempt.started_at);
    // A request of this agent waits: a warn stripe and the question at the bottom.
    let asks = app
        .waiting_for_user()
        .find(|r| r.task_id.as_str() == a.task.task.id && r.agent == a.attempt.agent);
    let area = if asks.is_some() {
        let block = Block::new()
            .borders(Borders::LEFT)
            .border_set(ratatui::symbols::border::THICK)
            .border_style(Style::new().fg(Color::Yellow));
        let inner = block.inner(area);
        f.render_widget(block, area);
        inner
    } else {
        area
    };
    let [head, stream, ask] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(u16::from(asks.is_some())),
    ])
    .areas(area);
    if let Some(r) = asks {
        let what = r
            .tool
            .as_deref()
            .map_or_else(|| r.summary.clone(), |t| format!("{t}({})", r.summary));
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(
                        " ⚠ wants: {}",
                        first_line(&what, usize::from(ask.width).saturating_sub(25))
                    ),
                    Style::new().fg(Color::Yellow),
                ),
                Span::styled("  /approvals", dim()),
            ])),
            ask,
        );
    }
    let (glyph, style) = runtime_mark(&a.attempt.runtime);
    let marker = if selected && focused { "›" } else { " " };
    let label_style = if selected {
        Style::new().add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let label = a.label();
    let used = label.chars().count() + since.chars().count() + 8;
    let place = first_line(&a.place(), usize::from(head.width).saturating_sub(used));
    let pad = usize::from(head.width)
        .saturating_sub(label.chars().count() + place.chars().count() + since.chars().count() + 7);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(marker, Style::new().fg(ACCENT)),
            Span::styled(glyph, style),
            Span::styled(format!(" {label}"), label_style),
            Span::styled(format!("   {place}"), dim()),
            Span::raw(" ".repeat(pad)),
            Span::styled(since.to_owned(), dim()),
        ])),
        head,
    );
    let lines: &[Line<'static>] = a.stream.map_or(&[], |t| t.lines());
    let height = usize::from(stream.height);
    let shown: Vec<Line<'_>> = if lines.is_empty() {
        vec![Line::styled("  waiting for output…", dim())]
    } else {
        lines[lines.len().saturating_sub(height)..]
            .iter()
            .map(|l| {
                let mut spans = vec![Span::raw("  ")];
                spans.extend(l.spans.iter().cloned());
                Line::from(spans)
            })
            .collect()
    };
    f.render_widget(Paragraph::new(shown), stream);
}

/// The text width inside a box drawn in `area`: borders and a one-column margin.
fn inner_width(area: Rect) -> usize {
    usize::from(area.width).saturating_sub(4).max(1)
}

/// `lines` broken into pieces of at most `width` characters.
fn wrapped(lines: &[String], width: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            out.push(String::new());
            continue;
        }
        out.extend(chars.chunks(width).map(|c| c.iter().collect::<String>()));
    }
    out
}

/// The focused box: a waiting request, or a plan awaiting approval.
/// A waiting request's box: its title and lines, wrapped, never cut: the user must see
/// all of what they allow. Every row of the chosen option stays highlighted.
fn request_box(
    app: &App,
    index: usize,
    choice: usize,
    answer: &str,
    area: Rect,
) -> Option<(String, Vec<Line<'static>>)> {
    let a = app.approvals.get(index)?;
    let lines = crate::approving::request_lines(a, choice, answer);
    let title = if app.approvals.len() > 1 {
        format!(
            "request {} of {} · tab next",
            index + 1,
            app.approvals.len()
        )
    } else {
        format!("request {}", a.id)
    };
    let width = inner_width(area);
    let styled = lines
        .iter()
        .flat_map(|l| {
            let chosen = l.starts_with('❯');
            wrapped(std::slice::from_ref(l), width)
                .into_iter()
                .map(move |row| {
                    if chosen {
                        Line::styled(row, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
                    } else {
                        Line::raw(row)
                    }
                })
        })
        .collect();
    Some((title, styled))
}

fn modal(app: &App, m: &crate::app::Modal, frame: &mut Frame<'_>, area: Rect) {
    use crate::app::Modal;
    let (title, lines) = match m {
        Modal::Approvals {
            index,
            answer,
            choice,
        } => {
            let Some(shown) = request_box(app, *index, *choice, answer.text(), area) else {
                return;
            };
            shown
        }
        Modal::Model {
            settings,
            row,
            column,
        } => (
            "/model — model and effort per profile and CLI".to_owned(),
            crate::picker::lines(settings.as_deref(), *row, *column),
        ),
        Modal::Sandbox { check, choice } => (
            "/sandbox — normal or sandbox mode".to_owned(),
            crate::sandbox::lines(app, check.as_ref(), *choice),
        ),
        Modal::Resume { list, at } => (
            "/resume — conversations of this folder".to_owned(),
            crate::chat::resume_lines(list, *at),
        ),
        Modal::Settings { values, row } => (
            "/settings — saved in config.toml".to_owned(),
            crate::settings::lines(values.as_deref(), *row),
        ),
        Modal::Plan { plan, scroll, .. } => {
            let lines = plan.as_ref().map_or_else(
                || vec!["loading the plan…".to_owned()],
                |p| crate::approving::plan_lines(p),
            );
            let shown = wrapped(&lines, inner_width(area))
                .into_iter()
                .skip(*scroll)
                .map(Line::raw)
                .collect();
            (
                "plan — 1 approve · 2 reject · 3 edit · ↑↓ scroll · esc later".to_owned(),
                shown,
            )
        }
    };
    let width = lines
        .iter()
        .map(Line::width)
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
    let body: Vec<Line<'_>> = lines
        .into_iter()
        .map(|l| {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(l.spans);
            Line::from(spans).style(l.style)
        })
        .collect();
    frame.render_widget(Clear, r);
    frame.render_widget(Paragraph::new(body).block(block), r);
}

/// The input line between two rules, with matching slash commands above it while one
/// is typed.
fn input(app: &App, f: &mut Frame<'_>, area: Rect) {
    let focused = app.focus == Focus::Input;
    let [above_rule, line_area, below_rule] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    f.render_widget(Paragraph::new(rule(area.width)), above_rule);
    f.render_widget(Paragraph::new(rule(area.width)), below_rule);
    let text = app.input.text();
    let line = if text.is_empty() {
        Line::from(vec![
            Span::styled(" › ", Style::new().fg(ACCENT)),
            Span::styled("talk to Chef, or / for commands", dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled(" › ", Style::new().fg(ACCENT)),
            Span::raw(text.to_owned()),
        ])
    };
    f.render_widget(Paragraph::new(line), line_area);
    if focused {
        let x = line_area.x + 3 + u16::try_from(app.input.cursor()).unwrap_or(u16::MAX);
        f.set_cursor_position((x.min(line_area.right().saturating_sub(1)), line_area.y));
        let hints = app.menu();
        if !hints.is_empty() {
            let rows = u16::try_from(hints.len()).unwrap_or(u16::MAX).min(area.y);
            let above = Rect::new(area.x, area.y - rows, area.width, rows);
            let chosen = app.completion.min(hints.len() - 1);
            let lines: Vec<Line<'_>> = hints
                .iter()
                .enumerate()
                .map(|(i, (name, arg, what))| {
                    let mark = if i == chosen { "›" } else { " " };
                    let name_style = if i == chosen {
                        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().fg(ACCENT)
                    };
                    Line::from(vec![
                        Span::styled(mark.to_owned(), Style::new().fg(ACCENT)),
                        Span::styled(format!("{name:<13}"), name_style),
                        Span::raw(format!("{:<32}", first_line(arg, 32))),
                        // 1 mark + 13 name + 32 argument + 2 spaces before it (#152).
                        Span::styled(
                            format!(
                                "  {}",
                                first_line(what, usize::from(area.width).saturating_sub(48))
                            ),
                            dim(),
                        ),
                    ])
                })
                .collect();
            f.render_widget(Clear, above);
            f.render_widget(Paragraph::new(lines), above);
        }
    }
}

/// The last thing to tell the user.
fn notice(app: &App, f: &mut Frame<'_>, area: Rect) {
    if let Some(o) = &app.offer {
        let dir = o.dirs.get(o.at).map_or("", String::as_str);
        let more = if o.dirs.len() > 1 {
            format!(" · tab other ({}/{})", o.at + 1, o.dirs.len())
        } else {
            String::new()
        };
        f.render_widget(
            Paragraph::new(Line::styled(
                format!(" work in {}? enter yes{more} · esc stay", short_dir(dir)),
                Style::new().fg(Color::Yellow),
            )),
            area,
        );
        return;
    }
    if app.notice.is_none()
        && let Some(last) = app.happenings.last()
    {
        let width = usize::from(area.width).saturating_sub(18);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" event ", dim()),
                Span::raw(first_line(last, width)),
                Span::styled("  ctrl+e all", dim()),
            ])),
            area,
        );
        return;
    }
    if let Some(n) = &app.notice {
        f.render_widget(
            Paragraph::new(Line::styled(
                format!(
                    " {}",
                    first_line(n, usize::from(area.width).saturating_sub(2))
                ),
                Style::new().fg(Color::Yellow),
            )),
            area,
        );
    }
}

/// A box over the panes, centred. One with more lines than the panes have rows shows a
/// page from `scroll` on and says how to scroll and where it is.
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
    let shown = usize::from(high.saturating_sub(2)).max(1);
    let last = p.lines.len().saturating_sub(shown);
    let from = p.scroll.min(last);
    let mut block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(Color::Cyan));
    block = if last == 0 {
        block.title(format!(" {} — any key closes ", p.title))
    } else {
        block
            .title(format!(
                " {} — ↑↓ pgup pgdn scroll · other keys close ",
                p.title
            ))
            .title_bottom(format!(
                " {}–{} of {} ",
                from + 1,
                (from + shown).min(p.lines.len()),
                p.lines.len()
            ))
    };
    let lines: Vec<Line<'_>> = p
        .lines
        .iter()
        .skip(from)
        .take(shown)
        .map(|l| Line::raw(format!(" {l}")))
        .collect();
    frame.render_widget(Clear, r);
    frame.render_widget(Paragraph::new(lines).block(block), r);
}

fn list(app: &App, f: &mut Frame<'_>, area: Rect) {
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

fn task(app: &App, f: &mut Frame<'_>, area: Rect) {
    let focused = app.focus == Focus::Task;
    let Some(o) = &app.opened else {
        let hint = Paragraph::new(vec![
            title("task", focused),
            Line::styled(" select a task and press Enter", dim()),
        ]);
        f.render_widget(hint, area);
        return;
    };
    let title = if o.report.is_some() {
        format!("task {} · report", o.id)
    } else if o.decisions {
        format!("task {} · Chef's decisions", o.id)
    } else if o.debate {
        format!("task {} · debate", o.id)
    } else {
        format!("task {}", o.id)
    };
    let [title_area, inner] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
    f.render_widget(Paragraph::new(self::title(&title, focused)), title_area);
    let header = header(app, &o.id);
    let rows = u16::try_from(header.len()).unwrap_or(u16::MAX);
    let [head, stream] =
        Layout::vertical([Constraint::Length(rows), Constraint::Min(1)]).areas(inner);
    f.render_widget(Paragraph::new(header), head);
    let drawn;
    let lines: &[Line<'static>] = if let Some(r) = &o.report {
        drawn = crate::report::lines(r);
        &drawn
    } else if o.decisions {
        drawn = o
            .detail
            .as_ref()
            .map_or_else(Vec::new, crate::decisions::lines);
        &drawn
    } else if o.debate {
        drawn = o
            .detail
            .as_ref()
            .map_or_else(Vec::new, crate::debate::lines);
        &drawn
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
                "/plan to review the plan  ",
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
