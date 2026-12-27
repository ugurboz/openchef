//! `/away` (D-079): while the user is away, Chef decides what would have asked them and new tasks
//! start in the sandbox. The top bar says AWAY; a message to Chef while away asks
//! whether to turn it off, never turns it off by itself (the user may only be glancing).

use crossterm::event::KeyCode;
use openchef_api::AwayWire;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

use crate::app::{App, Cmd, Modal};

/// The box's choices: "Yes" (turn it off) then "No".
const YES: usize = 0;
const NO: usize = 1;
/// Quiet for this long after turning away on, a message means the user is back.
const GONE: time::Duration = time::Duration::minutes(5);

impl App {
    /// The switch as read; turning on again (here or from Chef) asks again later.
    pub(crate) fn got_away(&mut self, w: AwayWire) -> Vec<Cmd> {
        if !w.on {
            self.away_asked = false;
            // Chef turned it off: the box asks nothing any more.
            if matches!(self.modal, Some(Modal::Away { .. })) {
                self.modal = None;
                self.modal_opened = None;
            }
        } else if self.away.is_some_and(|before| !before.on) {
            self.away_here = self.now;
        }
        self.away = Some(w);
        Vec::new()
    }

    /// The daemon set the switch: say so in the status bar.
    pub(crate) fn away_saved(&mut self, w: AwayWire) -> Vec<Cmd> {
        self.notice = Some(
            match (w.on, w.sandbox) {
                (false, _) => "Away off: requests come to you again.",
                (true, true) => {
                    "Away on: nothing asks you, Chef decides; new tasks run in the sandbox."
                }
                (true, false) => {
                    "Away on: nothing asks you, Chef decides; new tasks run on the host."
                }
            }
            .to_owned(),
        );
        self.got_away(w)
    }

    /// Away runs new tasks in the sandbox now, whatever `[sandbox] default` says (#394).
    #[must_use]
    pub fn away_sandbox(&self) -> bool {
        self.away.is_some_and(|w| w.on && w.sandbox)
    }

    /// After a message to Chef: the first one while away asks whether to turn it off,
    /// but not one of a user who has not left yet (#704).
    pub(crate) fn ask_away(&mut self) {
        let away = self.away.is_some_and(|w| w.on);
        let here = self.away_here.zip(self.now);
        if here.is_some_and(|(last, now)| now - last < GONE) {
            self.away_here = self.now;
            return;
        }
        if away && !self.away_asked && self.modal.is_none() {
            self.away_asked = true;
            self.modal = Some(Modal::Away { choice: NO });
            // Keys typed just before the box appeared must not answer it.
            self.modal_opened = self.now;
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn away_key(&mut self, k: KeyCode, mut choice: usize) -> Vec<Cmd> {
        let answer = match k {
            KeyCode::Up | KeyCode::Down => {
                choice = if choice == YES { NO } else { YES };
                None
            }
            KeyCode::Char('1') => Some(YES),
            KeyCode::Char('2') => Some(NO),
            KeyCode::Enter => Some(choice),
            _ => None,
        };
        match answer {
            Some(YES) => {
                self.modal_opened = None;
                vec![Cmd::SetAway(AwayWire {
                    on: false,
                    sandbox: false,
                })]
            }
            Some(_) => {
                self.modal_opened = None;
                self.notice = Some("still away · /away off when you are back".to_owned());
                Vec::new()
            }
            None => {
                self.modal = Some(Modal::Away { choice });
                Vec::new()
            }
        }
    }
}

/// The box: the question and its two answers, `❯` on the highlighted one.
#[must_use]
pub fn lines(choice: usize) -> Vec<Line<'static>> {
    let mut out = vec![Line::raw("You are away. Turn it off?"), Line::raw("")];
    for (i, text) in ["Yes", "No"].iter().enumerate() {
        out.push(if i == choice {
            Line::styled(
                format!("❯ {}. {text}", i + 1),
                Style::new()
                    .fg(crate::view::ACCENT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Line::raw(format!("  {}. {text}", i + 1))
        });
    }
    out.push(Line::styled(
        "↑↓ choose · enter · esc keeps it",
        Style::new().fg(Color::DarkGray),
    ));
    out
}
