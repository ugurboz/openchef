//! The project menu of the top bar (the approved mock-up, 2026-12-18): the project's name
//! opens the projects worked in lately, to go to one without typing a path.

use crossterm::event::KeyCode;
use openchef_api::ProjectWire;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Focus, Modal};

/// How many projects the menu offers: with "Open a folder…" every choice has a digit.
const SHOWN: usize = 8;

impl App {
    /// Asks for the projects; the menu opens when they arrive.
    pub(crate) fn open_projects(&self) -> Vec<Cmd> {
        vec![Cmd::Projects(self.cwd.clone())]
    }

    /// The projects worked in, last first: the menu, on the one that is open.
    pub(crate) fn got_projects(&mut self, mut list: Vec<ProjectWire>) -> Vec<Cmd> {
        // A box opened since then is not replaced.
        if self.modal.is_none() {
            list.truncate(SHOWN);
            let at = list
                .iter()
                .position(|p| here(&self.cwd, p))
                .unwrap_or_default();
            self.modal = Some(Modal::Projects { list, at });
        }
        Vec::new()
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn projects_key(
        &mut self,
        k: KeyCode,
        list: Vec<ProjectWire>,
        at: usize,
    ) -> Vec<Cmd> {
        // The row after the last project is "Open a folder…".
        let folder = list.len();
        let chosen = match k {
            KeyCode::Enter => Some(at),
            KeyCode::Char(c) => c
                .to_digit(10)
                .and_then(|d| usize::try_from(d).ok())
                .and_then(|d| d.checked_sub(1))
                .filter(|i| *i <= folder),
            _ => None,
        };
        let Some(i) = chosen else {
            let at = match k {
                KeyCode::Up => at.saturating_sub(1),
                KeyCode::Down => (at + 1).min(folder),
                _ => at,
            };
            self.modal = Some(Modal::Projects { list, at });
            return Vec::new();
        };
        self.modal_opened = None;
        let Some(p) = list.get(i) else {
            self.input.set("/cd ");
            self.focus = Focus::Input;
            return Vec::new();
        };
        if here(&self.cwd, p) {
            return Vec::new();
        }
        let dir = std::path::Path::new(&p.path);
        if !dir.is_dir() {
            self.notice = Some(format!("{} is not there any more", p.path));
            return Vec::new();
        }
        // The open conversation belongs to the project left behind: Earlier chats has it.
        let mut cmds = self.move_to(dir);
        cmds.extend(self.new_conversation());
        self.notice = Some(format!("now in {}", crate::view::short_dir(&p.path)));
        cmds
    }
}

/// Whether `cwd` is in project `p`.
fn here(cwd: &str, p: &ProjectWire) -> bool {
    std::path::Path::new(cwd).starts_with(&p.path)
}

/// The menu's rows: `❯ 1. name ✓  ~/path`, then "Open a folder…".
#[must_use]
pub fn lines(list: &[ProjectWire], at: usize, cwd: &str) -> Vec<Line<'static>> {
    const NAME: usize = 24;
    let style = |i: usize| {
        if i == at {
            Style::new()
                .fg(crate::view::ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        }
    };
    let mark = |i: usize| if i == at { "❯" } else { " " };
    let names: Vec<String> = list
        .iter()
        .map(|p| crate::transcript::first_line(&p.name, NAME))
        .collect();
    let widest = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
    let mut out: Vec<Line<'static>> = list
        .iter()
        .zip(names)
        .enumerate()
        .map(|(i, (p, name))| {
            let tick = if here(cwd, p) { "✓" } else { " " };
            Line::from(vec![
                Span::styled(
                    format!("{} {}. {name:<widest$} {tick}", mark(i), i + 1),
                    style(i),
                ),
                Span::styled(
                    format!("  {}", crate::view::short_dir(&p.path)),
                    Style::new().fg(Color::DarkGray),
                ),
            ])
        })
        .collect();
    let i = list.len();
    out.push(Line::styled(
        format!("{} {}. Open a folder…", mark(i), i + 1),
        style(i),
    ));
    out
}
