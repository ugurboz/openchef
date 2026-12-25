//! The `▾` menus of the line under the input (the approved mock-up, 2026-12-18): a
//! small box of values with what each means, to click or pick with the arrows.

use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};
use crate::input::Command;
use crate::quick::Row;

/// The values a menu offers. Permissions lists the usual modes; the rest stay a
/// `/permissions` away.
#[must_use]
pub const fn values(row: Row) -> &'static [&'static str] {
    match row {
        Row::Permissions => &["manual", "acceptEdits", "plan", "auto"],
        Row::Mode => &["isolated", "team"],
        Row::Away | Row::Sandbox | Row::Chef | Row::Agent | Row::Importance | Row::Profile => &[],
    }
}

/// The menu's title.
#[must_use]
pub const fn title(row: Row) -> &'static str {
    match row {
        Row::Permissions => "What agents may do",
        Row::Mode => "How a task's steps run",
        Row::Away | Row::Sandbox | Row::Chef | Row::Agent | Row::Importance | Row::Profile => "",
    }
}

impl App {
    /// Opens `row`'s menu on its current value.
    pub(crate) fn open_menu(&mut self, row: Row) -> Vec<Cmd> {
        let now = self.menu_value(row);
        let at = values(row).iter().position(|v| *v == now).unwrap_or(0);
        self.modal = Some(Modal::Menu { row, at });
        Vec::new()
    }

    fn menu_value(&self, row: Row) -> String {
        match row {
            Row::Permissions => self.permissions().to_owned(),
            Row::Mode => self.mode().to_owned(),
            Row::Away | Row::Sandbox | Row::Chef | Row::Agent | Row::Importance | Row::Profile => {
                String::new()
            }
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn menu_key(&mut self, k: KeyCode, row: Row, at: usize) -> Vec<Cmd> {
        let all = values(row);
        let chosen = match k {
            KeyCode::Up => {
                self.modal = Some(Modal::Menu {
                    row,
                    at: at.saturating_sub(1),
                });
                return Vec::new();
            }
            KeyCode::Down => {
                self.modal = Some(Modal::Menu {
                    row,
                    at: (at + 1).min(all.len().saturating_sub(1)),
                });
                return Vec::new();
            }
            KeyCode::Enter => all.get(at),
            KeyCode::Char(c) => c
                .to_digit(10)
                .and_then(|d| usize::try_from(d).ok())
                .and_then(|d| d.checked_sub(1))
                .and_then(|i| all.get(i)),
            _ => None,
        };
        let Some(value) = chosen else {
            self.modal = Some(Modal::Menu { row, at });
            return Vec::new();
        };
        self.modal_opened = None;
        let value = (*value).to_owned();
        match row {
            Row::Permissions => self.command(Command::Permissions(value)),
            Row::Mode => self.command(Command::Mode(value)),
            Row::Away | Row::Sandbox | Row::Chef | Row::Agent | Row::Importance | Row::Profile => {
                Vec::new()
            }
        }
    }
}

/// The menu's rows: `❯ 1. value   what it means`, the current value marked `✓`.
#[must_use]
pub fn lines(app: &App, row: Row, at: usize) -> Vec<Line<'static>> {
    let now = app.menu_value(row);
    let all = values(row);
    let shown = |v: &str| {
        if row == Row::Mode {
            crate::footer::mode_words(v).to_owned()
        } else {
            v.to_owned()
        }
    };
    let widest = all
        .iter()
        .map(|v| shown(v).chars().count())
        .max()
        .unwrap_or(0);
    let mut out = Vec::with_capacity(all.len() + 1);
    for (i, v) in all.iter().enumerate() {
        let mark = if i == at { "❯" } else { " " };
        let tick = if *v == now { " ✓" } else { "  " };
        let style = if i == at {
            Style::new()
                .fg(crate::view::ACCENT)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new()
        };
        out.push(Line::from(vec![
            Span::styled(
                format!("{mark} {}. {:<widest$}{tick}", i + 1, shown(v)),
                style,
            ),
            Span::styled(
                format!("  {}", crate::quick::about(app, row, v)),
                Style::new().fg(Color::DarkGray),
            ),
        ]));
    }
    out
}
