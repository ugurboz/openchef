//! Drawing the state (D-043): a pure function of [`App`], so every screen is a
//! `TestBackend` snapshot.

use std::fmt::Write as _;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use openchef_config::Layout as LayoutKind;

use crate::agents::Agent;
use crate::app::{App, Focus, Link, START_IT};
use crate::click::{Section, Target};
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
/// Filled surfaces instead of borders (2026-12-18): a section, and the one open.
const SURFACE: Color = Color::Indexed(236);
pub(crate) const SURFACE_ON: Color = Color::Indexed(239);
/// Warnings and what waits for the user: a dark gold that reads on white and on black,
/// where the terminal's own yellow is pale on a light theme (#704).
pub(crate) const WARN: Color = Color::Indexed(136);
/// The columns of ` › ` before the typed text.
const INPUT_MARK: usize = 3;
/// The most rows of the `/` menu; more scroll with the selection.
const MENU_ROWS: usize = 10;

pub(crate) fn dim() -> Style {
    Style::new().fg(DIM)
}

pub(crate) fn status_style(status: &str) -> Style {
    match status {
        "running" | "planning" | "reviewing" => Style::new().fg(ACCENT),
        "done" => Style::new().fg(Color::Green),
        "awaiting_approval" | "waiting_quota" => Style::new().fg(WARN),
        "needs_attention" | "failed" => Style::new().fg(Color::Red),
        _ => dim(),
    }
}

pub(crate) fn status_icon(status: &str) -> &'static str {
    match status {
        "running" | "planning" | "reviewing" => "●",
        "done" => "✓",
        "awaiting_approval" | "waiting_quota" => "⏸",
        "needs_attention" => "!",
        "failed" | "cancelled" => "✗",
        _ => "○",
    }
}

/// A task's glyph and colour: its status, unless Chef said that its goal was not reached.
pub(crate) fn task_mark(t: &openchef_api::TaskWire) -> (&'static str, Style) {
    if t.missed() {
        ("!", Style::new().fg(WARN))
    } else {
        (status_icon(&t.status), status_style(&t.status))
    }
}

/// A runtime's glyph and colour, as the mockup draws them.
pub(crate) fn runtime_mark(runtime: &str) -> (&'static str, Style) {
    match runtime {
        "claude" => ("✻", Style::new().fg(ACCENT)),
        "codex" => ("◆", Style::new().fg(Color::Indexed(110))),
        "agy" => ("●", Style::new().fg(Color::Indexed(108))),
        "opencode" => ("▲", Style::new().fg(Color::Indexed(180))),
        "cursor" => ("◇", Style::new().fg(Color::Indexed(146))),
        _ => ("•", dim()),
    }
}

/// A title line over a region: bold when the region has the keys.
pub(crate) fn title(text: &str, focused: bool) -> Line<'static> {
    let style = if focused {
        Style::new().add_modifier(Modifier::BOLD)
    } else {
        dim()
    };
    Line::styled(format!(" {text}"), style)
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

/// The most rows a notice takes over the input.
const TOLD_ROWS: usize = 3;

/// Draws `app`: header, centre and right column, notice line, input between two rules,
/// key line, status line.
pub fn view(app: &App, f: &mut Frame<'_>) {
    app.hits.borrow_mut().clear();
    let extra = crate::footer::extra_lines(app);
    let (typed, _) = app
        .input
        // The box's two sides and its send button take six columns.
        .rows(usize::from(f.area().width).saturating_sub(INPUT_MARK + 6));
    // A long message wraps; it leaves most of the screen to the conversation.
    let most = usize::from(f.area().height / 4).clamp(1, 8);
    let input_rows = u16::try_from(typed.len().min(most)).unwrap_or(1);
    let told = told(app, f.area().width);
    let [top, body, notice_area, prompt, keys_area, bottom] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(u16::try_from(told.len()).unwrap_or(1).max(1)),
        Constraint::Length(2 + input_rows),
        Constraint::Length(1),
        Constraint::Length(1 + u16::try_from(extra.len()).unwrap_or(0)),
    ])
    .areas(f.area());
    header_line(app, f, top);
    let side = app.side && body.width >= WIDE;
    let centre_area = if side {
        let [centre, right] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(SIDE_WIDTH)]).areas(body);
        crate::side_panel::right_column(app, f, right);
        centre
    } else {
        body
    };
    if app.clis_open {
        crate::clis::screen(app, f, centre_area);
    } else if app.focus == Focus::Task && app.opened.is_some() {
        task(app, f, centre_area);
    } else if app.work || (app.focus == Focus::List && !side) {
        crate::task_list::list(app, f, centre_area);
    } else {
        centre(app, f, centre_area);
    }
    notice(app, told, f, notice_area);
    input(app, f, prompt);
    f.render_widget(
        Paragraph::new(fit(
            crate::footer::mode_line(app, keys_area),
            usize::from(keys_area.width),
        )),
        keys_area,
    );
    let width = usize::from(bottom.width);
    let mut quota = crate::footer::quota_summary(app);
    // Without room for the numbers the way to the screen stays (#592).
    if quota.chars().count() + 25 > width {
        crate::footer::CLIS_LABEL.clone_into(&mut quota);
    }
    let quota_width = u16::try_from(quota.chars().count()).unwrap_or(0);
    // One column apart, so Chef's state never runs into the quota.
    let status_width = bottom.width.saturating_sub(quota_width + 1);
    if quota_width > 0 && status_width >= 24 {
        let at = Rect::new(bottom.x + status_width + 1, bottom.y, quota_width, 1);
        app.hits.borrow_mut().push((at, crate::click::Target::Clis));
        f.render_widget(Paragraph::new(Line::styled(quota, dim())), at);
    }
    let width = if status_width >= 24 {
        usize::from(status_width)
    } else {
        width
    };
    let mut status = vec![fit(crate::footer::status_line(app), width)];
    status.extend(extra.into_iter().map(|l| fit(l, width)));
    f.render_widget(
        Paragraph::new(status),
        Rect {
            width: u16::try_from(width).unwrap_or(bottom.width),
            ..bottom
        },
    );
    if let Some(p) = &app.popup {
        app.popup_scroll.set(popup(p, f, centre_area, body));
    }
    if let Some(m) = &app.modal {
        modal(app, m, f, centre_area, body);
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
        Link::Connecting => Some(("connecting to the OpenChef service…".to_owned(), WARN)),
        // The notice below offers to start it (#606).
        Link::Down(why) if *why == openchef_api::Error::NotRunning.to_string() => {
            Some(("The OpenChef service is not running".to_owned(), Color::Red))
        }
        Link::Down(why) => Some((
            format!(
                "OpenChef service unreachable: {}; retrying",
                first_line(why, 100)
            ),
            Color::Red,
        )),
    };
    if let Some((text, color)) = banner {
        f.render_widget(
            Paragraph::new(first_line(&text, usize::from(area.width)))
                .style(Style::new().fg(Color::Black).bg(color)),
            area,
        );
        return;
    }
    let section = app.section();
    let segment = |label: String, s: Section| {
        let style = if section == s {
            crate::chat::quiet().add_modifier(Modifier::BOLD)
        } else {
            // Not DIM: the terminal's grey is dark on a light theme, the surface is not (#702).
            Style::new().bg(SURFACE).fg(Color::Indexed(245))
        };
        (
            Span::styled(format!("  {label}  "), style),
            Some(Target::Section(s)),
        )
    };
    let running = app.agents().len();
    let mut agents = if running == 0 {
        "Agents".to_owned()
    } else {
        format!("Agents {running}")
    };
    if !app.approvals.is_empty() {
        agents.push_str(" •");
    }
    let segments = [
        segment("Chat".to_owned(), Section::Chat),
        segment(agents, Section::Agents),
        segment("Work".to_owned(), Section::Work),
    ];
    let seg_width: usize = segments.iter().map(|(s, _)| s.width()).sum();
    let name = " ◉ OpenChef";
    // D-079: while away, the top bar says so before anything else on its right.
    let away = if app.away.is_some_and(|w| w.on) {
        " AWAY "
    } else {
        ""
    };
    let new_chat = "+ New chat ";
    let width = usize::from(area.width);
    let right = away.chars().count() + 1 + new_chat.chars().count();
    let start = width.saturating_sub(seg_width) / 2;
    let [project, branch, talk] = header_place(app, start.saturating_sub(name.chars().count() + 2));
    let place: usize = [name, &project, &branch, &talk]
        .iter()
        .map(|s| s.chars().count())
        .sum();
    let start = start.max(place + 1);
    let pad = start.saturating_sub(place);
    let gap = width.saturating_sub(start + seg_width + right);
    let mut items = vec![
        (
            Span::styled(name, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
            None,
        ),
        (Span::styled(project, dim()), Some(Target::Projects)),
        (Span::styled(branch, dim()), None),
        (Span::styled(talk, dim()), Some(Target::Chats)),
        (Span::raw(" ".repeat(pad)), None),
    ];
    items.extend(segments);
    items.extend([
        (Span::raw(" ".repeat(gap)), None),
        (
            Span::styled(
                away,
                Style::new()
                    .fg(Color::Black)
                    .bg(WARN)
                    .add_modifier(Modifier::BOLD),
            ),
            Some(Target::Away),
        ),
        (Span::raw(" "), None),
        (
            Span::styled(new_chat, Style::new().fg(ACCENT)),
            Some(Target::NewChat),
        ),
    ]);
    f.render_widget(
        Paragraph::new(crate::click::line(items, area, &app.hits)),
        area,
    );
}

/// ` · <project> ▾`, ` on <branch>` and ` · <conversation>` in `room` characters (#422):
/// the branch goes first, then the conversation's name is cut, then the project's.
fn header_place(app: &App, room: usize) -> [String; 3] {
    let cwd = std::path::Path::new(&app.cwd);
    let project = if app.chat.project.is_empty() {
        cwd.file_name()
            .map_or_else(|| app.cwd.clone(), |n| n.to_string_lossy().into_owned())
    } else {
        app.chat.project.clone()
    };
    if project.is_empty() {
        return Default::default();
    }
    // The branch is the folder's: a conversation of another project does not show it.
    let same = cwd.iter().any(|part| part == project.as_str());
    let project = format!(" · {} ▾", first_line(&project, room.saturating_sub(5)));
    let label = app.chat.label();
    let branch = app
        .cwd_branch
        .as_ref()
        .filter(|_| same)
        .map_or_else(String::new, |b| format!(" on {b}"));
    let left = room.saturating_sub(project.chars().count());
    let needed = if label.is_empty() { 0 } else { 13 };
    let branch = if branch.chars().count() + needed <= left {
        branch
    } else {
        String::new()
    };
    let left = left.saturating_sub(branch.chars().count() + 3);
    let label = if label.is_empty() || left < 4 {
        String::new()
    } else {
        format!(" · {}", first_line(label, left))
    };
    [project, branch, label]
}

/// The working directory with the home directory as `~`.
pub(crate) fn short_dir(cwd: &str) -> String {
    // `home_dir`, as `folders.rs`: Windows usually sets no `HOME`.
    short_dir_in(cwd, std::env::home_dir().as_deref())
}

/// [`short_dir`] with `home` given; cut by path components, so `/home/al` does not
/// shorten `/home/alice` (#206).
fn short_dir_in(cwd: &str, home: Option<&std::path::Path>) -> String {
    let rest = home
        .filter(|h| !h.as_os_str().is_empty())
        .and_then(|h| std::path::Path::new(cwd).strip_prefix(h).ok());
    match rest {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => cwd.to_owned(),
    }
}

/// `7s`, `2m05s`.
fn took(secs: i64) -> String {
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s}s"),
        (m, s) => format!("{m}m{s:02}s"),
    }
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
    let (mut lines, copies) = crate::chat::marked_lines(&app.chat, width, &|id| {
        let t = app.tasks.iter().find(|t| t.id == id)?;
        (t.status == "done").then(|| crate::page::of(&t.repo).is_some())
    });
    if lines.is_empty() {
        lines.push(Line::styled(
            " say something to Chef below; tab watches an agent",
            dim(),
        ));
    }
    // With the daemon down nobody thinks: the message waits for the next daemon (D-122)
    // and the line comes back with it.
    if let Some(wait) = app
        .chat
        .waiting
        .filter(|_| app.link == crate::app::Link::Up)
    {
        let secs = app
            .since(wait.since)
            .map_or(0, |d| d.whole_seconds().max(0));
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(
                " chef › ",
                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}… {} · esc stops", app.chef_doing(), took(secs)),
                dim(),
            ),
        ]));
    }
    let height = usize::from(talk.height);
    let last = lines.len().saturating_sub(height);
    app.chat_scroll.set((last, height.saturating_sub(2).max(1)));
    let back = app.chat.back.min(last);
    let first = last - back;
    let mut lines: Vec<Line<'_>> = lines.into_iter().skip(first).take(height).collect();
    // The top and bottom rows say how many more rows there are instead (#607).
    let mut shown_rows = lines.len();
    let hidden = usize::from(first > 0);
    if hidden > 0
        && let Some(row) = lines.first_mut()
    {
        *row = Line::styled(format!(" ↑ {} more rows · wheel or pgup", first + 1), dim());
    }
    if back > 0
        && let Some(bottom) = lines.last_mut()
    {
        *bottom = Line::styled(format!(" ↓ {back} more rows · pgdn"), dim());
        shown_rows -= 1;
    }
    let top = talk.y
        + talk
            .height
            .saturating_sub(u16::try_from(lines.len()).unwrap_or(0));
    for (line, col, wide, mark) in copies {
        if let Some(row) = line
            .checked_sub(first)
            .filter(|r| (hidden..shown_rows).contains(r))
            .and_then(|r| u16::try_from(r).ok())
        {
            let at = Rect::new(talk.x + col, top + row, wide, 1).intersection(talk);
            let target = match mark {
                crate::chat::Mark::Copy(i) => Target::Copy(i),
                crate::chat::Mark::Answer(i) => Target::Answer(i),
                crate::chat::Mark::Changes(m, t) => Target::Changes(m, t),
                crate::chat::Mark::Open(m, t) => Target::OpenPage(m, t),
                crate::chat::Mark::TakeBack(m, t) => Target::TakeBack(m, t),
            };
            app.hits.borrow_mut().push((at, target));
        }
    }
    f.render_widget(
        Paragraph::new(lines),
        Rect::new(talk.x, top, talk.width, talk.bottom().saturating_sub(top)),
    );
    if strip_rows > 0 {
        agent_strip(app, &agents, shown, f, strip);
    }
}

/// One line per running agent under the conversation: what runs, where, for how long and
/// what it does now.
fn agent_strip(app: &App, agents: &[Agent<'_>], shown: usize, f: &mut Frame<'_>, strip: Rect) {
    let width = usize::from(strip.width);
    let focused = app.focus == Focus::Agents;
    let at = app.cell_index(agents.len());
    let more = agents.len() - shown;
    let hidden = if more > 0 {
        format!(" · {more} more")
    } else {
        String::new()
    };
    let title = format!(" working now{hidden} ");
    let rule = format!(
        "──{title}{}",
        "─".repeat(width.saturating_sub(title.chars().count() + 2))
    );
    let mut rows = vec![Line::styled(rule, dim())];
    // The selected agent stays in view as the arrows move past the last shown row.
    let first = at.saturating_sub(shown.saturating_sub(1));
    for (row, (i, a)) in agents
        .iter()
        .enumerate()
        .skip(first)
        .take(shown)
        .enumerate()
    {
        let y = strip.y + 1 + u16::try_from(row).unwrap_or(u16::MAX);
        if y < strip.bottom() {
            app.hits
                .borrow_mut()
                .push((Rect::new(strip.x, y, strip.width, 1), Target::Agent(i)));
        }
        let (glyph, style) = runtime_mark(&a.attempt.runtime);
        let selected = focused && i == at;
        let mark = if selected { "›" } else { " " };
        let doing = app
            .streams
            .get(&a.attempt.id)
            .and_then(crate::transcript::Transcript::doing)
            .unwrap_or_default();
        let text = format!(
            "{}   {}   {}   {doing}",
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
    // The way back, to click (esc still works).
    let (text, target) = if app.zoom {
        (" ‹ All agents", Target::Unzoom)
    } else {
        (" ‹ Chat", Target::Section(Section::Chat))
    };
    let mut items = vec![(Span::styled(text, Style::new().fg(ACCENT)), Some(target))];
    // Only on one agent: a stray click on the board stops nothing.
    if app.zoom && app.stop_asked {
        items.push((Span::raw("   "), None));
        items.push((Span::raw("Stop it? Finished steps stay.  "), None));
        items.push((
            Span::styled(" Stop ", Style::new().fg(Color::White).bg(Color::Red)),
            Some(Target::StopNow),
        ));
        items.push((Span::raw("  "), None));
        items.push((
            Span::styled(" Keep going ", crate::chat::quiet()),
            Some(Target::KeepGoing),
        ));
    } else if app.zoom {
        items.push((Span::raw("   "), None));
        items.push((
            Span::styled("Stop this task", Style::new().fg(Color::Red)),
            Some(Target::Stop),
        ));
    }
    let rows = crate::click::rows(items, area.width);
    let high = u16::try_from(rows.len()).unwrap_or(1);
    let [back, area] = Layout::vertical([Constraint::Length(high), Constraint::Min(1)]).areas(area);
    for (items, at) in rows.into_iter().zip(back.rows()) {
        f.render_widget(Paragraph::new(crate::click::line(items, at, &app.hits)), at);
    }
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

/// The requests the home screen suggests; a click puts one in the input.
pub(crate) const EXAMPLES: [&str; 2] = [
    "add a refund when a booking is cancelled",
    "fix the flaky login test",
];

/// The home screen: the icon, one line of welcome, then what ended lately in this folder
/// (or, for a first visit, two example requests) and the earlier chats, centred.
fn welcome(app: &App, f: &mut Frame<'_>, area: Rect) {
    let mut lines: Vec<Line<'_>> = Vec::new();
    let mut targets: Vec<(usize, Target)> = Vec::new();
    // Nothing can work without a coding CLI: say so before asking what to build (#704).
    let no_cli = app
        .clis
        .as_ref()
        .is_some_and(|d| !d.native.iter().any(|s| s.found) && d.acp.is_empty());
    let first = if no_cli {
        "No coding CLI is installed, so Chef cannot work yet. Install one, such as \
         Claude Code or Codex, then check /clis."
    } else {
        "What should we build? Tell Chef below; it plans the work with you."
    };
    lines.extend(
        crate::chat::wrap(first, usize::from(area.width).saturating_sub(2))
            .into_iter()
            .map(|l| Line::raw(l).centered()),
    );
    lines.push(Line::raw(""));
    if !lately_lines(app, &mut lines, &mut targets) && !no_cli {
        for (i, example) in EXAMPLES.iter().enumerate() {
            targets.push((lines.len(), Target::Example(i)));
            lines.push(
                Line::from(vec![
                    Span::styled("› ", Style::new().fg(ACCENT)),
                    Span::styled(format!("{example:<40}"), dim()),
                ])
                .centered(),
            );
        }
    }
    earlier_lines(app, &mut lines, &mut targets);
    let icon = welcome_icon(app);
    // On a low terminal the lists matter more than the icon.
    let above = if icon.len() + lines.len() <= usize::from(area.height) {
        icon.len()
    } else {
        0
    };
    lines.splice(0..0, icon.into_iter().take(above));
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .min(area.height);
    let top = area.y + area.height.saturating_sub(height) / 2;
    // The lists' rows and the link below them click.
    let wide = u16::try_from(EARLIER_WIDTH)
        .unwrap_or(area.width)
        .min(area.width);
    let x = area.x + area.width.saturating_sub(wide) / 2;
    for (row, target) in targets {
        let y = top.saturating_add(u16::try_from(row + above).unwrap_or(u16::MAX));
        if y < top + height {
            app.hits
                .borrow_mut()
                .push((Rect::new(x, y, wide, 1), target));
        }
    }
    f.render_widget(
        Paragraph::new(lines),
        Rect::new(area.x, top, area.width, height),
    );
}

/// The icon, lit while connected, and what the folder is.
fn welcome_icon(app: &App) -> Vec<Line<'static>> {
    let lit = if app.link == Link::Up {
        usize::try_from(app.ticks % 8).unwrap_or(0)
    } else {
        0
    };
    let mut lines: Vec<Line<'static>> = crate::icon::lines(lit)
        .into_iter()
        .map(|l| Line::styled(format!("{l:<13}"), Style::new().fg(ACCENT)).centered())
        .collect();
    lines.push(Line::raw(""));
    if let Some(kind) = &app.cwd_kind {
        lines.push(Line::styled(kind.clone(), dim()).centered());
        lines.push(Line::raw(""));
    }
    lines
}

/// The folder's work that ended in the last day, newest first, at most three: a user who
/// comes back sees what became of it (#604). `false` when there is none.
fn lately_lines(app: &App, lines: &mut Vec<Line<'_>>, targets: &mut Vec<(usize, Target)>) -> bool {
    const SHOWN: usize = 3;
    let Some(now) = app.now else {
        return false;
    };
    let here = std::path::Path::new(&app.cwd);
    let rfc = &time::format_description::well_known::Rfc3339;
    let mut ended: Vec<(time::OffsetDateTime, usize)> = app
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.repo.is_empty() && here.starts_with(&t.repo))
        .filter(|(_, t)| matches!(t.status.as_str(), "done" | "failed" | "needs_attention"))
        .filter_map(|(i, t)| Some((time::OffsetDateTime::parse(&t.updated_at, rfc).ok()?, i)))
        .filter(|(at, _)| now - *at < time::Duration::days(1))
        .collect();
    ended.sort_by(|a, b| b.cmp(a));
    if ended.is_empty() {
        return false;
    }
    lines.push(Line::styled(format!("{:<EARLIER_WIDTH$}", "Finished lately"), dim()).centered());
    for (_, i) in ended.into_iter().take(SHOWN) {
        let t = &app.tasks[i];
        let when = crate::chat::when(&t.updated_at, app.now, app.local_offset);
        let (mark, colour, state) = match t.status.as_str() {
            "done" if t.missed() => ("! ", WARN, "goal not reached · "),
            "done" if t.done_note().is_some() => ("✓ ", Color::Green, "changed no file · "),
            "done" if t.unmerged => ("✓ ", WARN, "not merged · "),
            "done" => ("✓ ", Color::Green, ""),
            "failed" => ("✗ ", Color::Red, "failed · "),
            _ => ("! ", WARN, "needs you · "),
        };
        let tail = format!(" {state}{when}");
        let room = EARLIER_WIDTH.saturating_sub(tail.chars().count() + 2);
        let label = first_line(&t.prompt, room);
        targets.push((lines.len(), Target::Task(i)));
        lines.push(
            Line::from(vec![
                Span::styled(mark, Style::new().fg(colour)),
                Span::raw(format!("{label:<room$}")),
                Span::styled(tail, dim()),
            ])
            .centered(),
        );
    }
    true
}

/// The width of the home screen's list of earlier conversations.
const EARLIER_WIDTH: usize = 60;

/// The home screen's earlier conversations under a heading, then a link to all of them;
/// nothing in a folder without any.
fn earlier_lines(app: &App, lines: &mut Vec<Line<'_>>, targets: &mut Vec<(usize, Target)>) {
    if app.earlier.is_empty() {
        return;
    }
    lines.push(Line::raw(""));
    lines.push(Line::styled(format!("{:<EARLIER_WIDTH$}", "Earlier chats"), dim()).centered());
    for (i, c) in app.earlier.iter().enumerate() {
        let when = crate::chat::when(&c.updated_at, app.now, app.local_offset);
        let room = EARLIER_WIDTH.saturating_sub(when.chars().count() + 3);
        let label = first_line(c.name.as_deref().unwrap_or(&c.title), room);
        targets.push((lines.len(), Target::Earlier(i)));
        lines.push(
            Line::from(vec![
                Span::styled("› ", Style::new().fg(ACCENT)),
                Span::raw(format!("{label:<room$}")),
                Span::styled(format!(" {when}"), dim()),
            ])
            .centered(),
        );
    }
    lines.push(Line::raw(""));
    targets.push((lines.len(), Target::Chats));
    let all = format!("{:<EARLIER_WIDTH$}", "All chats ›");
    lines.push(Line::styled(all, Style::new().fg(ACCENT)).centered());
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
        // The card first: its `Answer ›` lies on top of it (#590).
        app.hits.borrow_mut().push((area, Target::Agent(0)));
        cell(app, &agents[0], at == 0, focused, f, area);
        return;
    }
    // A blank row between the top card and the ones below.
    let [top, _gap, bottom] = Layout::vertical([
        Constraint::Ratio(1, 2),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    app.hits.borrow_mut().push((top, Target::Agent(0)));
    cell(app, &agents[0], at == 0, focused, f, top);
    let columns = u32::try_from(below).unwrap_or(1);
    let cells = Layout::horizontal((0..below).map(|_| Constraint::Ratio(1, columns))).split(bottom);
    for (i, r) in cells.iter().enumerate() {
        // One column apart, so two cards' edges never touch.
        let inner = if i > 0 {
            Rect::new(r.x + 1, r.y, r.width.saturating_sub(1), r.height)
        } else {
            *r
        };
        app.hits.borrow_mut().push((*r, Target::Agent(i + 1)));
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
    let mut items = Vec::new();
    for (i, a) in agents.iter().enumerate() {
        let (glyph, style) = runtime_mark(&a.attempt.runtime);
        let selected = i == at;
        let text_style = if selected {
            Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            dim()
        };
        let tab = Some(Target::Agent(i));
        items.push((Span::raw(" "), None));
        items.push((Span::styled(glyph, style), tab));
        items.push((Span::styled(format!(" {} ", a.label()), text_style), tab));
        items.push((Span::styled("│", dim()), None));
    }
    f.render_widget(
        Paragraph::new(crate::click::line(items, bar, &app.hits)),
        bar,
    );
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

/// The bottom line of a card whose agent waits for the user: what it wants, and a
/// button to answer.
fn ask_line(app: &App, r: &openchef_core::Approval, f: &mut Frame<'_>, ask: Rect) {
    let what = r
        .tool
        .as_deref()
        .map_or_else(|| r.summary.clone(), |t| format!("{t}({})", r.summary));
    f.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            format!(
                " ⚠ wants: {}",
                first_line(&what, usize::from(ask.width).saturating_sub(25))
            ),
            Style::new().fg(WARN).add_modifier(Modifier::BOLD),
        )])),
        ask,
    );
    let answer = " Answer › ";
    let wide = u16::try_from(answer.chars().count()).unwrap_or(0);
    if ask.width > wide + 20 {
        let button = Rect::new(ask.right() - wide, ask.y, wide, 1);
        f.render_widget(
            Paragraph::new(Span::styled(answer, Style::new().fg(Color::Black).bg(WARN))),
            button,
        );
        app.hits.borrow_mut().push((button, Target::Request(r.id)));
    }
}

/// One agent: `glyph runtime · model   task › step › role`, then its latest events.
fn cell(app: &App, a: &Agent<'_>, selected: bool, focused: bool, f: &mut Frame<'_>, area: Rect) {
    let since = &elapsed(app, &a.attempt.started_at);
    // A request of this agent waits: a warn stripe and the question at the bottom.
    let asks = app.waiting_for_user().find(|r| {
        r.task_id
            .as_ref()
            .is_some_and(|t| t.as_str() == a.task.task.id)
            && r.agent == a.attempt.agent
    });
    // Each agent is a card (the approved mock-up); its edge says whether it needs you.
    let edge = if asks.is_some() {
        Style::new().fg(WARN)
    } else if selected {
        Style::new().fg(ACCENT)
    } else {
        dim()
    };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(edge);
    let area = if area.height >= 4 && area.width >= 12 {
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
        ask_line(app, r, f, ask);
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
        // Wrapped: the end of a line is where an error says why.
        page_of_rows(
            lines,
            0,
            height,
            usize::from(stream.width).saturating_sub(2),
        )
        .into_iter()
        .map(|mut l| {
            l.spans.insert(0, Span::raw("  "));
            l
        })
        .collect()
    };
    f.render_widget(Paragraph::new(shown), stream);
}

/// The text width inside a box drawn in `area`: borders and a one-column margin.
fn inner_width(area: Rect) -> usize {
    usize::from(area.width).saturating_sub(4).max(1)
}

/// `lines` broken into pieces of at most `width` columns, after the last space
/// that fits (a word wider than a row is cut). No character is dropped: a box shows
/// exactly what the user allows.
fn wrapped(lines: &[String], width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let chars: Vec<char> = line.chars().collect();
        let mut rest = chars.as_slice();
        // By columns, not characters: emoji and CJK take two (#704).
        while rest.iter().map(|c| crate::chat::cols(*c)).sum::<usize>() > width {
            let fit = crate::chat::fitting(rest.iter().copied(), width);
            let cut = rest[..fit]
                .iter()
                .rposition(|c| *c == ' ')
                .map_or(fit, |i| i + 1);
            out.push(rest[..cut].iter().collect());
            rest = &rest[cut..];
        }
        out.push(rest.iter().collect());
    }
    out
}

/// A plan's line wrapped at `width`; a step's detail (`   verify  …`) goes on under its
/// text, not under its label.
fn under_label(line: &str, width: usize) -> Vec<String> {
    const INDENT: usize = 11;
    let detail = line.starts_with("   ") && line.chars().count() > width && width > 2 * INDENT;
    if !detail {
        return wrapped(&[line.to_owned()], width);
    }
    let label: String = line.chars().take(INDENT).collect();
    let text: String = line.chars().skip(INDENT).collect();
    wrapped(&[text], width - INDENT)
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            if i == 0 {
                format!("{label}{row}")
            } else {
                format!("{:INDENT$}{row}", "")
            }
        })
        .collect()
}

/// `line` wrapped at `width`; an answer (`❯ 2. …`, `  2. …`) goes on under its text,
/// not under its number (#395).
fn hanging(line: &str, width: usize) -> Vec<String> {
    let rows = wrapped(&[line.to_owned()], width);
    let digits = line
        .chars()
        .skip(2)
        .take_while(char::is_ascii_digit)
        .count();
    let numbered = digits > 0 && line.chars().skip(2 + digits).take(2).eq(". ".chars());
    let indent = 2 + digits + 2;
    let Some(first) = rows
        .first()
        .filter(|_| numbered && rows.len() > 1 && width > indent + 1)
    else {
        return rows;
    };
    let rest: String = line.chars().skip(first.chars().count()).collect();
    let mut out = vec![first.clone()];
    out.extend(
        wrapped(&[rest], width - indent)
            .into_iter()
            .map(|r| format!("{:indent$}{r}", "")),
    );
    out
}

/// A waiting request's box: its title and lines, wrapped, never cut: the user must see
/// all of what they allow. Every row of the chosen option stays highlighted. Taller
/// than `area`, what it asks for scrolls (pgup pgdn) while its heading and answers stay.
fn request_box(
    app: &App,
    index: usize,
    choice: usize,
    answer: &str,
    area: Rect,
) -> Option<(String, Vec<Line<'static>>)> {
    let a = app.approvals.get(index)?;
    let lines = crate::approving::request_lines(a, choice, answer, (app.now, app.chat.id));
    let other = a
        .task_id
        .as_ref()
        .and_then(|t| other_project(app, t.as_str()));
    let mut title = if app.approvals.len() > 1 {
        format!(
            "request {} of {} · tab next",
            index + 1,
            app.approvals.len()
        )
    } else {
        format!("request {}", a.id)
    };
    let width = inner_width(area);
    let rows = |part: &[String]| -> Vec<Line<'static>> {
        part.iter()
            .flat_map(|l| {
                let chosen = l.starts_with('❯');
                hanging(l, width).into_iter().map(move |row| {
                    if chosen {
                        Line::styled(row, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
                    } else {
                        Line::raw(row)
                    }
                })
            })
            .collect()
    };
    let start = lines.len().min(2);
    let end = lines[start..]
        .iter()
        .position(String::is_empty)
        .map_or(lines.len(), |i| start + i);
    let (head, body, tail) = (
        rows(&other.map_or_else(
            || lines[..start].to_vec(),
            |o| {
                let mut head = lines[..start].to_vec();
                head.insert(1.min(start), format!("For another project: {o}"));
                head
            },
        )),
        rows(&lines[start..end]),
        rows(&lines[end..]),
    );
    let room = usize::from(area.height)
        .saturating_sub(2 + head.len() + tail.len())
        .max(1);
    let last = body.len().saturating_sub(room);
    app.request_scroll_max.set(last);
    app.request_page.set(room);
    let scroll = if app.request_scroll.0 == a.id {
        app.request_scroll.1.min(last)
    } else {
        0
    };
    if last > 0 {
        title = format!(
            "{title} · pgup pgdn {}–{} of {}",
            scroll + 1,
            scroll + room,
            body.len()
        );
    }
    let mut shown = head;
    shown.extend(body.into_iter().skip(scroll).take(room));
    shown.extend(tail);
    Some((title, shown))
}

/// The folder of task `id` when it is not the one the user is in: its box opens over any
/// project, and a yes there must not be taken for work here.
fn other_project(app: &App, id: &str) -> Option<String> {
    let repo = &app.tasks.iter().find(|t| t.id == id)?.repo;
    let elsewhere = !repo.is_empty()
        && !app.cwd.is_empty()
        && !std::path::Path::new(&app.cwd).starts_with(repo);
    elsewhere.then(|| openchef_core::text::sanitize(repo))
}

/// The plan box (#421): the plan, then the question and its choices, which never get
/// cut; on a short screen the plan scrolls (pgup pgdn) instead.
fn plan_box(
    app: &App,
    id: &str,
    plan: Option<&openchef_api::PlanResult>,
    (scroll, choice): (usize, usize),
    note: &str,
    area: Rect,
) -> (String, Vec<Line<'static>>) {
    let width = inner_width(area);
    let mut text = plan.map_or_else(
        || vec!["loading the plan…".to_owned()],
        crate::approving::plan_lines,
    );
    if let Some(other) = other_project(app, id) {
        text.insert(0, format!("For another project: {other}"));
        text.insert(1, String::new());
    }
    let body: Vec<String> = text.iter().flat_map(|l| under_label(l, width)).collect();
    let tail: Vec<Line<'static>> = crate::approving::plan_choices(choice, note)
        .into_iter()
        .flat_map(|l| {
            let style = if l.starts_with('❯') {
                Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            wrapped(&[l], width)
                .into_iter()
                .map(move |row| Line::styled(row, style))
        })
        .collect();
    let room = usize::from(area.height)
        .saturating_sub(2 + tail.len())
        .max(1);
    let last = body.len().saturating_sub(room);
    app.plan_scroll.set((last, room));
    let scroll = scroll.min(last);
    let mut title = format!("plan · {id} — ↑↓ enter · esc later");
    if last > 0 {
        title = format!(
            "{title} · pgup pgdn {}–{} of {}",
            scroll + 1,
            scroll + room,
            body.len()
        );
    }
    let mut shown: Vec<Line<'static>> = body
        .into_iter()
        .skip(scroll)
        .take(room)
        .map(Line::raw)
        .collect();
    shown.extend(tail);
    (title, shown)
}

/// A `wide` by `high` box centred in `home`, the column the user reads, or in the whole
/// `area` when it does not fit there.
fn centred(home: Rect, area: Rect, wide: u16, high: u16) -> Rect {
    let room = if wide <= home.width { home } else { area };
    Rect::new(
        room.x + room.width.saturating_sub(wide) / 2,
        room.y + room.height.saturating_sub(high) / 2,
        wide,
        high,
    )
}

/// A box's title and lines; `None` when what it shows is gone.
fn modal_text(
    app: &App,
    m: &crate::app::Modal,
    area: Rect,
) -> Option<(String, Vec<Line<'static>>)> {
    use crate::app::Modal;
    Some(match m {
        Modal::Approvals {
            index,
            answer,
            choice,
        } => request_box(app, *index, *choice, answer.text(), area)?,
        Modal::Model {
            settings,
            row,
            column,
            picking,
        } => (
            "/model — model and effort per profile and CLI".to_owned(),
            match (settings.as_deref(), picking) {
                (Some(s), Some(at)) => {
                    crate::picker::list(s, (*row, *column), *at, usize::from(area.height))
                }
                (s, _) => crate::picker::lines(
                    s,
                    (*row, *column),
                    (inner_width(area), usize::from(area.height)),
                ),
            },
        ),
        Modal::Away { choice } => ("away".to_owned(), crate::away::lines(*choice)),
        Modal::Menu { row, at } => (
            crate::menu::title(*row).to_owned(),
            crate::menu::lines(app, *row, *at),
        ),
        Modal::Quick { row, settings } => (
            "Quick settings — ←→ change · ↑↓ move · esc close".to_owned(),
            crate::quick::lines(app, *row, settings.as_deref(), inner_width(area)),
        ),
        Modal::Sandbox { check, choice } => (
            "/sandbox — normal or sandbox mode".to_owned(),
            crate::sandbox::lines(app, check.as_ref(), *choice, inner_width(area)),
        ),
        Modal::Projects { list, at } => (
            "Project".to_owned(),
            crate::projects::lines(list, *at, &app.cwd),
        ),
        Modal::Resume { list, at } => (
            "/resume — conversations of this folder".to_owned(),
            crate::chat::resume_lines(
                list,
                *at,
                app.now,
                app.local_offset,
                &app.cwd,
                inner_width(area),
            ),
        ),
        Modal::Settings { values, row } => (
            "/settings — saved in config.toml".to_owned(),
            crate::settings::lines(values.as_deref(), *row, inner_width(area)),
        ),
        Modal::Memory { data, row } => (
            "/memory — what Chef learned".to_owned(),
            crate::memory::lines(data.as_deref(), *row, inner_width(area), &|at| {
                crate::chat::when(at, app.now, app.local_offset)
            }),
        ),
        Modal::Plan {
            id,
            plan,
            scroll,
            choice,
            note,
        } => plan_box(
            app,
            id,
            plan.as_deref(),
            (*scroll, *choice),
            note.text(),
            area,
        ),
    })
}

fn modal(app: &App, m: &crate::app::Modal, frame: &mut Frame<'_>, home: Rect, area: Rect) {
    let Some((title, lines)) = modal_text(app, m, area) else {
        return;
    };
    let fixed = if let crate::app::Modal::Memory { data, .. } = m {
        crate::memory::widest(data.as_deref(), inner_width(area), &|at| {
            crate::chat::when(at, app.now, app.local_offset)
        })
    } else {
        0
    };
    let width = lines
        .iter()
        .map(Line::width)
        .chain([title.chars().count(), fixed])
        .max()
        .unwrap_or(0)
        .saturating_add(6);
    let wide = u16::try_from(width).unwrap_or(u16::MAX).min(area.width);
    let high = u16::try_from(lines.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let r = modal_place(m, home, area, (wide, high));
    let room = usize::from(high.saturating_sub(2)).max(1);
    let from = scrolled_to(m, &lines, room);
    let mut block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(WARN))
        .title(format!(" {title} "));
    if let Some(from) = from {
        let (first, all) = (from + 1, lines.len());
        block = block.title_bottom(format!(" {first}–{} of {all} ", from + room));
    }
    let body: Vec<Line<'_>> = lines
        .into_iter()
        .skip(from.unwrap_or(0))
        .map(|l| {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(l.spans);
            Line::from(spans).style(l.style)
        })
        .collect();
    choice_hits(app, &body, r);
    // The chat's words cut in half on both sides of a centred box read as noise.
    if !matches!(
        m,
        crate::app::Modal::Menu { .. } | crate::app::Modal::Projects { .. }
    ) {
        let beside = Rect {
            x: home.x,
            width: home.width,
            ..r
        };
        frame.render_widget(Clear, beside);
    }
    frame.render_widget(Clear, r);
    frame.render_widget(Paragraph::new(body).block(block), r);
}

/// The first line to show of a box with more than `room` lines, so that its chosen row
/// (`›` or `❯`) is in view; `None` when all fit. Requests, plans and the list of models
/// cut themselves to the screen.
fn scrolled_to(m: &crate::app::Modal, lines: &[Line<'_>], room: usize) -> Option<usize> {
    use crate::app::Modal;
    let cuts_itself = matches!(
        m,
        Modal::Approvals { .. }
            | Modal::Plan { .. }
            | Modal::Model {
                picking: Some(_),
                ..
            }
    );
    if cuts_itself || lines.len() <= room {
        return None;
    }
    let chosen = lines.iter().position(|l| {
        let mut text = l.spans.iter().flat_map(|s| s.content.chars());
        matches!(text.find(|c| *c != ' '), Some('›' | '❯'))
    });
    Some(crate::picker::first_shown(
        chosen.unwrap_or(0),
        lines.len(),
        room,
    ))
}

/// Where a box opens: a `▾` menu at what it belongs to, the line under the input or the
/// project's name on top; any other in the middle.
fn modal_place(m: &crate::app::Modal, home: Rect, area: Rect, size: (u16, u16)) -> Rect {
    let (wide, high) = size;
    let y = match m {
        crate::app::Modal::Menu { .. } => area.bottom().saturating_sub(high),
        crate::app::Modal::Projects { .. } => area.y,
        crate::app::Modal::Approvals { .. }
        | crate::app::Modal::Model { .. }
        | crate::app::Modal::Resume { .. }
        | crate::app::Modal::Settings { .. }
        | crate::app::Modal::Memory { .. }
        | crate::app::Modal::Sandbox { .. }
        | crate::app::Modal::Away { .. }
        | crate::app::Modal::Quick { .. }
        | crate::app::Modal::Plan { .. } => return centred(home, area, wide, high),
    };
    Rect::new(area.x + 1, y, wide.min(area.width.saturating_sub(1)), high)
}

/// A box's numbered choices (`❯ 1. Yes`, `  2. No`) click as their number.
fn choice_hits(app: &App, body: &[Line<'_>], r: Rect) {
    if let Some(crate::app::Modal::Model {
        settings: Some(s),
        row,
        picking: Some(at),
        ..
    }) = &app.modal
    {
        for line in 0..body.len() {
            let y = r.y + 1 + u16::try_from(line).unwrap_or(u16::MAX);
            if let Some(i) = crate::picker::entry_at(s, *row, *at, line, body.len()) {
                app.hits.borrow_mut().push((
                    Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1),
                    Target::Model(i),
                ));
            }
        }
        return;
    }
    let quick = matches!(app.modal, Some(crate::app::Modal::Quick { .. }));
    for (row, line) in body.iter().enumerate() {
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        // The panel's `‹ value ›`: each arrow steps its row's value.
        if quick {
            let label = text.trim_start_matches([' ', '❯']).trim_start();
            let at = crate::quick::ROWS
                .iter()
                .position(|q| label.starts_with(q.label_text()));
            let y = r.y + 1 + u16::try_from(row).unwrap_or(u16::MAX);
            for (arrow, forward) in [('‹', false), ('›', true)] {
                let column = text.chars().position(|c| c == arrow);
                if let (Some(i), Some(column)) = (at, column)
                    && y + 1 < r.bottom()
                {
                    let x = r.x + 1 + u16::try_from(column).unwrap_or(u16::MAX);
                    app.hits
                        .borrow_mut()
                        .push((Rect::new(x, y, 1, 1), Target::Step(i, forward)));
                }
            }
            continue;
        }
        let mut chars = text.trim_start_matches(' ').chars();
        let lead = chars.next();
        let rest: String = chars.collect();
        let rest = if lead == Some('❯') {
            rest.trim_start().to_owned()
        } else if text.starts_with("   ") {
            text.trim_start().to_owned()
        } else {
            continue;
        };
        let mut digits = rest.chars();
        if let (Some(d), Some('.')) = (digits.next(), digits.next())
            && d.is_ascii_digit()
        {
            let y = r.y + 1 + u16::try_from(row).unwrap_or(u16::MAX);
            if y + 1 < r.bottom() {
                app.hits.borrow_mut().push((
                    Rect::new(r.x + 1, y, r.width.saturating_sub(2), 1),
                    Target::Key(d),
                ));
            }
        }
    }
}

/// `↑` at the input box's lower right: lit and clickable once something is typed.
fn send_button(app: &App, f: &mut Frame<'_>, area: Rect) {
    let typed = !app.input.text().is_empty();
    let send = Rect::new(
        area.x,
        area.bottom().saturating_sub(1),
        3.min(area.width),
        1,
    );
    let style = if typed {
        Style::new()
            .fg(Color::Black)
            .bg(ACCENT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::new().bg(SURFACE).fg(Color::DarkGray)
    };
    f.render_widget(Paragraph::new(Span::styled(" ↑ ", style)), send);
    if typed {
        app.hits.borrow_mut().push((send, Target::Send));
    }
}

/// The input box, with matching slash commands above it while one is typed.
fn input(app: &App, f: &mut Frame<'_>, area: Rect) {
    let focused = app.focus == Focus::Input;
    // A rounded box with a send button, as in the approved mock-up (2026-12-18).
    let frame = Block::new()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(if focused {
            Style::new().fg(Color::Gray)
        } else {
            dim()
        });
    let inner = frame.inner(area);
    f.render_widget(frame, area);
    let send_width = 4;
    let [line_area, send_area] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(send_width)]).areas(inner);
    send_button(app, f, send_area);
    let (rows, (row, column)) = app
        .input
        .rows(usize::from(line_area.width).saturating_sub(INPUT_MARK));
    let height = usize::from(line_area.height);
    // The cursor's row stays in view.
    let first = (row + 1).saturating_sub(height);
    let mark = Span::styled(" › ", Style::new().fg(ACCENT));
    let lines: Vec<Line<'_>> = if app.input.text().is_empty() {
        vec![Line::from(vec![
            mark,
            Span::styled("talk to Chef, or / for commands", dim()),
        ])]
    } else {
        rows.into_iter()
            .enumerate()
            .skip(first)
            .take(height)
            .map(|(i, text)| {
                let head = if i == 0 {
                    mark.clone()
                } else {
                    Span::raw(" ".repeat(INPUT_MARK))
                };
                Line::from(vec![
                    head,
                    Span::raw(text.trim_end_matches('\n').to_owned()),
                ])
            })
            .collect()
    };
    f.render_widget(Paragraph::new(lines), line_area);
    if focused {
        let x = line_area.x + u16::try_from(INPUT_MARK + column).unwrap_or(u16::MAX);
        let y = line_area.y + u16::try_from(row - first).unwrap_or(0);
        f.set_cursor_position((x.min(line_area.right().saturating_sub(1)), y));
        let hints = app.menu();
        if !hints.is_empty() {
            let rows = hints.len().min(MENU_ROWS).min(usize::from(area.y));
            let high = u16::try_from(rows).unwrap_or(0);
            let above = Rect::new(area.x, area.y - high, area.width, high);
            let chosen = app.completion.min(hints.len() - 1);
            let first = (chosen + 1).saturating_sub(rows);
            // Every choice of a command shows where the screen has room for it.
            let widest = hints.iter().map(|h| h.1.chars().count()).max().unwrap_or(0);
            let arg_width = if area.width >= 120 {
                widest.max(32)
            } else {
                32
            };
            let lines: Vec<Line<'_>> = hints
                .iter()
                .enumerate()
                .skip(first)
                .take(rows)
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
                        Span::raw(format!("{:<arg_width$}", first_line(arg, arg_width))),
                        // 1 mark + 13 name + the argument + 2 spaces before it (#152).
                        Span::styled(
                            format!(
                                "  {}",
                                first_line(
                                    what,
                                    usize::from(area.width).saturating_sub(16 + arg_width)
                                )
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

/// The notice's rows: a sentence wraps, so its end is never cut (#628). One that needs more
/// than [`TOLD_ROWS`] (an error with all its reasons) ends in `…`.
fn told(app: &App, width: u16) -> Vec<String> {
    let Some(n) = &app.notice else {
        return Vec::new();
    };
    let width = usize::from(width).saturating_sub(2).max(1);
    // The offer to start the daemon stays whole, at the end, to click (#606).
    let (n, offer) = match n.strip_suffix(START_IT) {
        Some(text) if app.offers_start() => (text.trim_end(), true),
        _ => (n.as_str(), false),
    };
    // An error's reasons follow on lines of their own: keep them.
    let text = n.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    let mut rows = crate::chat::wrap(&openchef_core::text::sanitize(&text), width);
    if rows.len() > TOLD_ROWS {
        let rest = rows.split_off(TOLD_ROWS - 1).join(" ");
        rows.push(first_line(&rest, width));
    }
    if offer {
        let room = width.saturating_sub(START_IT.len() + 1);
        let row = match rows.pop() {
            Some(last) if last.chars().count() <= room => format!("{last} {START_IT}"),
            Some(last) if rows.len() + 1 >= TOLD_ROWS => {
                format!("{} {START_IT}", first_line(&last, room))
            }
            Some(last) => {
                rows.push(last);
                START_IT.to_owned()
            }
            None => START_IT.to_owned(),
        };
        rows.push(row);
    }
    rows
}

/// The last thing to tell the user.
fn notice(app: &App, told: Vec<String>, f: &mut Frame<'_>, area: Rect) {
    if app.notice.is_none()
        && let Some(last) = app.happenings.last()
    {
        // " event " before it, two spaces and "All events ›" after.
        let width = usize::from(area.width).saturating_sub(7 + 2 + 12);
        let line = crate::click::line(
            vec![
                (Span::styled(" event ", dim()), None),
                (Span::raw(first_line(&last.line, width)), None),
                (Span::raw("  "), None),
                (
                    Span::styled("All events ›", Style::new().fg(ACCENT)),
                    Some(Target::Events),
                ),
            ],
            area,
            &app.hits,
        );
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    let told_style = Style::new().fg(WARN).add_modifier(Modifier::BOLD);
    let last = told.len().saturating_sub(1);
    let offer = app.offers_start();
    let mut rows = Vec::with_capacity(told.len());
    for (i, r) in told.into_iter().enumerate() {
        let text = format!(" {r}");
        match text.strip_suffix(START_IT).filter(|_| offer && i == last) {
            // The click lands on the row the offer wrapped to (#606).
            Some(head) => {
                let y = area.y.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
                rows.push(crate::click::line(
                    vec![
                        (Span::styled(head.to_owned(), told_style), None),
                        (
                            Span::styled(START_IT, Style::new().fg(ACCENT)),
                            Some(Target::StartDaemon),
                        ),
                    ],
                    Rect {
                        y,
                        height: 1,
                        ..area
                    },
                    &app.hits,
                ));
            }
            None => rows.push(Line::styled(text, told_style)),
        }
    }
    f.render_widget(Paragraph::new(rows), area);
}

/// A box over the panes, centred. One with more lines than the panes have rows shows a
/// page from `scroll` on and says how to scroll and where it is. A line wider than the
/// box goes on in the next row. Returns the furthest scroll and the rows of a page.
fn popup(p: &crate::app::Popup, frame: &mut Frame<'_>, home: Rect, area: Rect) -> (usize, usize) {
    let width = p
        .lines
        .iter()
        .map(|l| Span::raw(l.as_str()).width())
        // The title says how to close it: never cut.
        .chain([p.title.chars().count() + " — any key closes ".len()])
        .max()
        .unwrap_or(0)
        .saturating_add(4);
    let wide = u16::try_from(width).unwrap_or(u16::MAX).min(area.width);
    let rows: Vec<(String, Style)> = p
        .lines
        .iter()
        .flat_map(|l| {
            let style = if p.diff { patch_style(l) } else { Style::new() };
            wrapped(std::slice::from_ref(l), usize::from(wide.saturating_sub(3)))
                .into_iter()
                .map(move |r| (r, style))
        })
        .collect();
    let high = u16::try_from(rows.len() + 2)
        .unwrap_or(u16::MAX)
        .min(area.height);
    let r = centred(home, area, wide, high);
    let shown = usize::from(high.saturating_sub(2)).max(1);
    let last = rows.len().saturating_sub(shown);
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
                (from + shown).min(rows.len()),
                rows.len()
            ))
    };
    let lines: Vec<Line<'_>> = rows
        .iter()
        .skip(from)
        .take(shown)
        .map(|(l, style)| Line::styled(format!(" {l}"), *style))
        .collect();
    frame.render_widget(Clear, r);
    frame.render_widget(Paragraph::new(lines).block(block), r);
    (last, shown)
}

/// A patch line's colour: files bold, places cyan, added green, removed red.
fn patch_style(line: &str) -> Style {
    if line.starts_with("diff ") || line.starts_with("+++") || line.starts_with("---") {
        Style::new().add_modifier(Modifier::BOLD)
    } else if line.starts_with("@@") {
        Style::new().fg(Color::Cyan)
    } else if line.starts_with('+') {
        Style::new().fg(Color::Green)
    } else if line.starts_with('-') {
        Style::new().fg(Color::Red)
    } else {
        Style::new()
    }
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
    let width = usize::from(inner.width);
    let header: Vec<Line<'static>> = header(app, &o.id, width)
        .into_iter()
        .map(|l| fit(l, width))
        .collect();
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
            .map_or_else(Vec::new, |d| crate::decisions::lines(d, app.local_offset));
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
    let shown: Vec<Line<'_>> = if lines.is_empty() {
        vec![Line::styled(
            "waiting for events…",
            Style::new().fg(Color::DarkGray),
        )]
    } else {
        page_of_rows(lines, o.back, height, usize::from(stream.width))
    };
    f.render_widget(Paragraph::new(shown), stream);
}

/// The rows shown of `lines` wrapped to `width` (#248): those ending with the line
/// `back` lines from the end; scrolled all the way back, the first page. Only the
/// lines near the page are wrapped.
fn page_of_rows(
    lines: &[Line<'static>],
    back: usize,
    height: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let end = lines.len().saturating_sub(back.min(lines.len()));
    let mut rows = std::collections::VecDeque::new();
    for l in lines[..end].iter().rev() {
        if rows.len() >= height {
            break;
        }
        for r in wrap_line(l, width).into_iter().rev() {
            rows.push_front(r);
        }
    }
    // Near the top the page fills with the lines after it.
    for l in &lines[end..] {
        if rows.len() >= height {
            break;
        }
        rows.extend(wrap_line(l, width));
    }
    let skip = rows.len().saturating_sub(height);
    let mut rows: Vec<_> = rows.into_iter().skip(skip).collect();
    rows.truncate(height);
    rows
}

/// `line` cut to `width` columns, ending in `…` when it does not fit (#317): for rows
/// that do not wrap.
fn fit(line: Line<'static>, width: usize) -> Line<'static> {
    if line.width() <= width {
        return line;
    }
    let mut left = width.saturating_sub(1);
    let mut spans = Vec::new();
    for span in line.spans {
        let whole = span.content.len();
        let fits = |c: &char| {
            let room = left.checked_sub(crate::chat::cols(*c));
            left = room.unwrap_or(left);
            room.is_some()
        };
        let piece: String = span.content.chars().take_while(fits).collect();
        let cut = piece.len() < whole;
        spans.push(Span::styled(piece, span.style));
        if cut {
            break;
        }
    }
    spans.push(Span::raw("…"));
    Line::from(spans).style(line.style)
}

/// Agents write `**words**` for bold: the plain text between such marks is bold and the
/// marks go. Marks inside a word (`2**3**4` in a command) are text.
pub(crate) fn emphasised(cells: &[(char, Style)]) -> Vec<(char, Style)> {
    let plain = Style::default();
    let at = |i: usize| cells.get(i).map(|(c, _)| *c);
    let mark = |i: usize| at(i) == Some('*') && at(i + 1) == Some('*');
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
    let mut out = Vec::with_capacity(cells.len());
    let mut i = 0;
    while i < cells.len() {
        let opens = mark(i) && !space(at(i + 2)) && (i == 0 || !word(at(i - 1)));
        let close = opens
            .then(|| {
                (i + 3..cells.len()).find(|&j| mark(j) && !space(at(j - 1)) && !word(at(j + 2)))
            })
            .flatten()
            .filter(|&j| [i, i + 1, j, j + 1].iter().all(|&m| cells[m].1 == plain));
        if let Some(j) = close {
            let bold = |s: Style| s.add_modifier(Modifier::BOLD);
            out.extend(cells[i + 2..j].iter().map(|(c, s)| (*c, bold(*s))));
            i = j + 2;
        } else {
            out.push(cells[i]);
            i += 1;
        }
    }
    out
}

/// Styled characters back into spans, one per run of a style.
pub(crate) fn spans_of(cells: &[(char, Style)]) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for &(c, style) in cells {
        match spans.last_mut() {
            Some(s) if s.style == style => s.content.to_mut().push(c),
            _ => spans.push(Span::styled(c.to_string(), style)),
        }
    }
    spans
}

/// `line` in rows of at most `width` columns, each span keeping its style. Rows
/// break between words; the next rows are indented two past the line's own indent
/// (#317), and a word wider than a row is cut.
fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let cells: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|s| s.content.chars().map(move |c| (c, s.style)))
        .collect();
    let cells = emphasised(&cells);
    let lead = cells.iter().take_while(|(c, _)| *c == ' ').count();
    let indent = if (lead + 2) * 2 < width { lead + 2 } else { 0 };
    let mut rows = Vec::new();
    let mut pos = 0;
    loop {
        let first = rows.is_empty();
        let room = if first { width } else { width - indent };
        let end = pos + crate::chat::fitting(cells[pos..].iter().map(|(c, _)| *c), room);
        // The last space that still leaves a word on the row; none cuts the word.
        let keep = pos + if first { lead } else { 0 };
        let cut = if end == cells.len() {
            end
        } else {
            (keep + 1..=end)
                .rev()
                .find(|&i| cells[i].0 == ' ')
                .unwrap_or(end)
        };
        let mut row = if first {
            Vec::new()
        } else {
            vec![Span::raw(" ".repeat(indent))]
        };
        row.extend(spans_of(&cells[pos..cut]));
        rows.push(Line::from(row).style(line.style));
        pos = cut;
        while cells.get(pos).is_some_and(|(c, _)| *c == ' ') {
            pos += 1;
        }
        if pos >= cells.len() {
            return rows;
        }
    }
}

/// The opened task's status, kind and mode, branch and debate spending; the request
/// cut to `width` with `…`, since the header's rows do not wrap.
fn header(app: &App, id: &str, width: usize) -> Vec<Line<'static>> {
    let Some(d) = app.opened.as_ref().and_then(|o| o.detail.as_ref()) else {
        return vec![Line::raw(""), Line::raw(""), Line::raw("")];
    };
    let t = &d.task;
    let mut kind = t.kind.clone();
    if t.mode != "isolated" {
        let _w = write!(kind, ", {}", crate::footer::mode_words(&t.mode));
    }
    if t.importance != "normal" {
        let _w = write!(kind, ", {} importance", t.importance);
    }
    let (icon, style) = task_mark(t);
    let mut status = vec![
        Span::styled(format!("{icon} {}", t.status.replace('_', " ")), style),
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
                Style::new().fg(WARN).add_modifier(Modifier::BOLD),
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
            first_line(&t.prompt, width.max(1)),
            Style::new().add_modifier(Modifier::ITALIC),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::path::{MAIN_SEPARATOR, Path};

    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};

    use super::{emphasised, fit, short_dir_in, spans_of, wrap_line, wrapped};

    fn text(l: &Line<'_>) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn double_stars_are_bold_and_code_keeps_its_own() {
        let cells: Vec<_> = "- **Fiş:** `a` ve **iki söz**, 2**3**4 ** x"
            .chars()
            .map(|c| (c, Style::default()))
            .collect();
        let spans = spans_of(&emphasised(&cells));
        let bold: Vec<&str> = spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(bold, ["Fiş:", "iki söz"]);
        assert_eq!(
            text(&Line::from(spans)),
            "- Fiş: `a` ve iki söz, 2**3**4 ** x"
        );
    }

    /// #317: a one-row line that does not fit ends in `…`; one that fits is kept.
    #[test]
    fn a_cut_line_ends_in_an_ellipsis() {
        let line = Line::from(vec![Span::raw(" ◉ Chef opus"), Span::raw(" · 1 agent")]);
        assert_eq!(text(&fit(line.clone(), 14)), " ◉ Chef opus …");
        assert_eq!(text(&fit(line.clone(), 22)), " ◉ Chef opus · 1 agent");
        // By columns: an emoji takes two, and the row still ends in `…`.
        let wide = Line::from(vec![Span::raw("🎉🎉"), Span::raw("🎉 done")]);
        assert_eq!(text(&fit(wide.clone(), 6)), "🎉🎉…");
        assert_eq!(text(&fit(wide, 7)), "🎉🎉🎉…");
    }

    /// #146 round 4: a request box wraps between words and loses no character, so
    /// the user sees exactly what they allow; a word wider than the box is cut.
    #[test]
    fn a_box_wraps_between_words_and_keeps_every_character() {
        let line = "  2. Yes, and don't ask again for curl commands in this project".to_owned();
        let rows = wrapped(std::slice::from_ref(&line), 52);
        assert_eq!(
            rows,
            [
                "  2. Yes, and don't ask again for curl commands in ",
                "this project"
            ]
        );
        assert_eq!(rows.concat(), line);
        let cmd = "echo \"a   b\"".to_owned();
        assert_eq!(wrapped(std::slice::from_ref(&cmd), 8).concat(), cmd);
        assert_eq!(wrapped(&["x".repeat(12)], 5), ["xxxxx", "xxxxx", "xx"]);
        assert_eq!(wrapped(&[String::new()], 5), [""]);
        // #704: by columns, so a box never cuts the right part of a wide row.
        assert_eq!(wrapped(&["日本 語語".to_owned()], 6), ["日本 ", "語語"]);
        assert_eq!(wrapped(&["🎉".repeat(4)], 5), ["🎉🎉", "🎉🎉"]);
    }

    /// #317: a long line wraps between words, and its next rows are indented under it.
    #[test]
    fn a_long_line_wraps_between_words_indented() {
        let line = Line::from(vec![
            Span::raw("  ● Bash  "),
            Span::raw("powershell -Command 'Get-Content cart.py,test_cart.py'"),
        ]);
        let rows: Vec<String> = wrap_line(&line, 30).iter().map(text).collect();
        assert_eq!(
            rows,
            [
                "  ● Bash  powershell -Command",
                "    'Get-Content",
                "    cart.py,test_cart.py'",
            ]
        );
        let long = Line::raw("x".repeat(25));
        let rows: Vec<String> = wrap_line(&long, 10).iter().map(text).collect();
        assert_eq!(
            rows,
            [
                "x".repeat(10),
                format!("  {}", "x".repeat(8)),
                format!("  {}", "x".repeat(7))
            ],
            "a word wider than the row is cut"
        );
        // By columns: an agent's emoji pushed the end of a full row off the screen.
        let wide = Line::raw("✅ tests ✅ lint ✅ docs");
        let rows: Vec<String> = wrap_line(&wide, 16).iter().map(text).collect();
        assert_eq!(rows, ["✅ tests ✅ lint", "  ✅ docs"]);
        let rows = wrap_line(&Line::raw("🎉".repeat(9)), 10);
        assert!(rows.iter().all(|r| r.width() <= 10), "{rows:?}");
        assert_eq!(
            wrap_line(&Line::raw(""), 10).len(),
            1,
            "an empty line is one row"
        );
    }

    /// #206: the home folder is cut at a path boundary, never in the middle of a name.
    #[test]
    fn home_is_shortened_only_at_a_folder_boundary() {
        let home = Some(Path::new("/home/al"));
        assert_eq!(
            short_dir_in("/home/al/x", home),
            format!("~{MAIN_SEPARATOR}x")
        );
        assert_eq!(short_dir_in("/home/al", home), "~");
        assert_eq!(short_dir_in("/home/alice/x", home), "/home/alice/x");
        assert_eq!(short_dir_in("/home/al/x", None), "/home/al/x");
    }
}
