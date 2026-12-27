//! `/memory` (#334): what Chef learned about the projects, how the agents did and what the
//! user answers to requests. Its switch is here, and each lesson can be forgotten.

use crossterm::event::{KeyCode, KeyEvent};
use openchef_api::{AnswerWire, LessonWire, MemoryWire, TrackWire};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};
use crate::view::{ACCENT, dim};

/// The most kinds of answers shown; the lessons come after them.
const ANSWERS: usize = 6;

impl App {
    pub(crate) fn open_memory(&mut self) -> Vec<Cmd> {
        self.modal = Some(Modal::Memory { data: None, row: 0 });
        vec![Cmd::GetMemory]
    }

    /// What the daemon holds now; dropped when the screen was closed meanwhile.
    pub(crate) fn got_memory(&mut self, m: Box<MemoryWire>) -> Vec<Cmd> {
        if let Some(Modal::Memory { data, row }) = self.modal.as_mut() {
            *row = (*row).min(m.lessons.len());
            *data = Some(m);
        }
        Vec::new()
    }

    /// Row 0 is the switch, then a row per lesson.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn memory_key(
        &mut self,
        k: KeyEvent,
        data: Option<Box<MemoryWire>>,
        mut row: usize,
    ) -> Vec<Cmd> {
        let mut cmds = Vec::new();
        if let Some(m) = &data {
            match k.code {
                KeyCode::Up => row = row.saturating_sub(1),
                KeyCode::Down => row = (row + 1).min(m.lessons.len()),
                KeyCode::Enter | KeyCode::Char(' ') if row == 0 => {
                    cmds.push(Cmd::SetMemory(!m.enabled));
                }
                KeyCode::Char('d') | KeyCode::Delete | KeyCode::Backspace => {
                    let lesson = row.checked_sub(1).and_then(|i| m.lessons.get(i));
                    cmds.extend(lesson.map(|l| Cmd::ForgetLesson(l.id)));
                }
                _ => {}
            }
        }
        self.modal = Some(Modal::Memory { data, row });
        cmds
    }
}

/// The screen; `row` is selected, `room` the columns inside the box, `when` tells a time as
/// the user reads it.
#[must_use]
pub fn lines(
    data: Option<&MemoryWire>,
    row: usize,
    room: usize,
    when: &dyn Fn(&str) -> String,
) -> Vec<Line<'static>> {
    let Some(m) = data else {
        return vec![Line::styled(" reading Chef's memory…", dim())];
    };
    let state = if m.enabled { "on" } else { "off" };
    let mut out = vec![Line::raw("")];
    out.push(if row == 0 {
        Line::from(vec![
            Span::styled(" › Chef's memory  ", bold().fg(ACCENT)),
            Span::styled(
                format!(" {state} "),
                bold().fg(ACCENT).add_modifier(Modifier::REVERSED),
            ),
        ])
    } else {
        Line::raw(format!("   Chef's memory   {state} "))
    });
    out.extend(note(
        if m.enabled {
            "Hints for Chef and the planners. They allow nothing by themselves."
        } else {
            "Nothing is written or read. What is below stays until you forget it."
        },
        room,
    ));
    if !m.agents.is_empty() {
        out.extend(heading("How the agents did (last 90 days)"));
        out.extend(tracks(&m.agents, room));
    }
    if !m.answers.is_empty() {
        out.extend(heading("What you answered (last 90 days)"));
        out.extend(m.answers.iter().take(ANSWERS).map(|a| answer(a, room)));
    }
    out.extend(heading("Lessons"));
    if m.lessons.is_empty() {
        out.extend(note("None yet. A finished task leaves one.", room));
    }
    for (i, l) in m.lessons.iter().enumerate() {
        if i + 1 == row {
            out.extend(whole(l, room, &when(&l.created_at)));
        } else {
            out.push(short(l, room));
        }
    }
    out.push(Line::raw(""));
    out.extend(note(
        if row == 0 {
            "↑↓ row · space on/off · esc close"
        } else {
            "↑↓ row · d forget it · esc close"
        },
        room,
    ));
    out
}

const fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

fn heading(title: &str) -> [Line<'static>; 2] {
    [Line::raw(""), Line::styled(format!("   {title}"), bold())]
}

fn note(text: &str, room: usize) -> Vec<Line<'static>> {
    indented(text, room, dim())
}

fn indented(text: &str, room: usize, style: Style) -> Vec<Line<'static>> {
    crate::chat::wrap(text, room.saturating_sub(4).max(1))
        .into_iter()
        .map(|l| Line::styled(format!("   {l}"), style))
        .collect()
}

/// A line per agent and kind of work, the agent named once.
fn tracks(all: &[TrackWire], room: usize) -> Vec<Line<'static>> {
    let width = |pick: fn(&TrackWire) -> &String| {
        all.iter()
            .map(|t| pick(t).chars().count())
            .max()
            .unwrap_or(0)
    };
    let (names, works) = (width(|t| &t.agent), width(|t| &t.work));
    let mut before = "";
    all.iter()
        .map(|t| {
            let name = if t.agent == before { "" } else { &t.agent };
            before = &t.agent;
            let findings = match t.findings {
                0 => String::new(),
                1 => " · 1 serious finding".to_owned(),
                n => format!(" · {n} serious findings"),
            };
            let did = format!(
                "{:<works$}  {} of {} passed{findings}",
                t.work, t.verified, t.attempts
            );
            let left = room.saturating_sub(names + 6).max(1);
            let did = crate::transcript::first_line(&did, left);
            Line::raw(format!("   {name:<names$}  {did}"))
        })
        .collect()
}

fn answer(a: &AnswerWire, room: usize) -> Line<'static> {
    let counts = match (a.allowed, a.denied) {
        (n, 0) => format!("allowed {n}×"),
        (0, n) => format!("refused {n}×"),
        (y, n) => format!("allowed {y}× · refused {n}×"),
    };
    let what = room.saturating_sub(counts.chars().count() + 5).max(1);
    Line::from(vec![
        Span::raw(format!(
            "   {}  ",
            crate::transcript::first_line(&a.what, what)
        )),
        Span::styled(counts, dim()),
    ])
}

fn short(l: &LessonWire, room: usize) -> Line<'static> {
    let project = crate::view::short_dir(&l.project);
    let line = format!("{project}  {}", l.text.replace('\n', " "));
    let line = crate::transcript::first_line(&line, room.saturating_sub(4).max(1));
    Line::raw(format!("   {line}"))
}

/// The selected lesson.
fn whole(l: &LessonWire, room: usize, when: &str) -> Vec<Line<'static>> {
    let project = crate::view::short_dir(&l.project);
    let mut out = vec![Line::styled(
        format!(" › {project}  {when}"),
        bold().fg(ACCENT),
    )];
    for paragraph in l.text.lines() {
        out.extend(indented(paragraph, room, Style::new()));
    }
    out
}
