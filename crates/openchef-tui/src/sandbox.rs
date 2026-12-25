//! `/sandbox` (D-067): switch new tasks between normal mode (agents on the host) and
//! sandbox mode (agents and verification in OpenChef's OS sandbox). Only through this
//! box, with a confirmation that starts on "No"; running tasks keep their mode.

use crossterm::event::KeyCode;
use openchef_api::SandboxCheckWire;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};

/// The confirmation's choices: "Yes, switch" then "No, keep".
const YES: usize = 0;
const NO: usize = 1;

/// The two modes side by side: what changes for new tasks. Short enough for an
/// 80-column terminal.
const COMPARISON: [(&str, &str, &str); 4] = [
    (
        "writes",
        "where your rules allow",
        "only the task's worktree",
    ),
    (
        "network",
        "where your rules allow",
        "as the sandbox policy allows",
    ),
    (
        "requests",
        "routine → Chef, critical → you",
        "Chef decides all, in the sandbox",
    ),
    (
        "overrule",
        "2 s window after Chef allows",
        "pending requests shown to you",
    ),
];
/// Width of the comparison's label column, then of its normal column.
const LABEL: usize = 10;
const COLUMN: usize = 32;

/// A mode's name.
#[must_use]
pub const fn name(sandbox: bool) -> &'static str {
    if sandbox { "sandbox" } else { "normal" }
}

impl App {
    /// Opens `/sandbox`; the machine's check arrives with the next answer.
    pub(crate) fn open_sandbox(&mut self) -> Vec<Cmd> {
        self.modal = Some(Modal::Sandbox {
            check: None,
            choice: NO,
        });
        // Keys typed just before the box appeared must not confirm (the approval guard).
        self.modal_opened = self.now;
        vec![Cmd::SandboxCheck]
    }

    /// Whether this machine can sandbox: shown in the open box.
    pub(crate) fn got_sandbox_check(&mut self, w: SandboxCheckWire) -> Vec<Cmd> {
        if let Some(Modal::Sandbox { check, .. }) = self.modal.as_mut() {
            *check = Some(w);
        }
        Vec::new()
    }

    /// The daemon saved the mode.
    pub(crate) fn sandbox_saved(&mut self, on: bool) -> Vec<Cmd> {
        self.sandbox = on;
        self.notice = Some(
            if on {
                "Sandbox mode on: new tasks run in the sandbox."
            } else {
                "Normal mode: new tasks run on the host."
            }
            .to_owned(),
        );
        Vec::new()
    }

    /// Unfinished tasks in this folder: they keep the mode they started in.
    fn running_here(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| t.repo == self.cwd && !openchef_api::finished(&t.status))
            .count()
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn sandbox_key(
        &mut self,
        k: KeyCode,
        check: Option<SandboxCheckWire>,
        mut choice: usize,
    ) -> Vec<Cmd> {
        // Until the machine is known to support it, the only way out is esc.
        if !check.as_ref().is_some_and(|c| c.supported) {
            self.modal = Some(Modal::Sandbox { check, choice });
            return Vec::new();
        }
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
                vec![Cmd::SetSandbox(!self.sandbox)]
            }
            Some(_) => {
                self.modal_opened = None;
                self.notice = Some(format!("kept {} mode", name(self.sandbox)));
                Vec::new()
            }
            None => {
                self.modal = Some(Modal::Sandbox { check, choice });
                Vec::new()
            }
        }
    }
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// The box: the current mode, the comparison, the running tasks' note and the
/// confirmation, or why this machine cannot sandbox.
#[must_use]
pub fn lines(
    app: &App,
    check: Option<&SandboxCheckWire>,
    choice: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let now = app.sandbox;
    let other = !now;
    let bold = Style::new().add_modifier(Modifier::BOLD);
    let mut out = vec![
        Line::from(vec![
            Span::raw("Now: "),
            Span::styled(format!("{} mode", name(now)), bold),
            Span::styled(" · applies to new tasks only", dim()),
        ]),
        Line::raw(""),
    ];
    let widest = COMPARISON.iter().map(|(_, _, s)| s.chars().count()).max();
    if LABEL + COLUMN + widest.unwrap_or(0) <= width {
        out.push(Line::from(vec![
            Span::raw(" ".repeat(LABEL)),
            Span::styled(format!("{:<COLUMN$}", "normal (on the host)"), bold),
            Span::styled("sandbox", bold),
        ]));
        for (what, normal, sandbox) in COMPARISON {
            out.push(Line::from(vec![
                Span::styled(format!("{what:<LABEL$}"), dim()),
                Span::raw(format!("{normal:<COLUMN$}")),
                Span::raw(sandbox),
            ]));
        }
    } else {
        // Too narrow for two columns (#704): each mode under the other.
        for (what, normal, sandbox) in COMPARISON {
            out.push(Line::from(vec![
                Span::styled(format!("{what:<LABEL$}"), dim()),
                Span::styled("normal  ", bold),
                Span::raw(normal),
            ]));
            out.push(Line::from(vec![
                Span::raw(" ".repeat(LABEL)),
                Span::styled("sandbox ", bold),
                Span::raw(sandbox),
            ]));
        }
    }
    out.push(Line::raw(""));
    let Some(check) = check else {
        out.push(Line::styled("checking the sandbox on this machine…", dim()));
        return out;
    };
    if !check.supported {
        let why = check.reason.as_deref().unwrap_or("no reason given");
        out.push(Line::styled(
            format!("The sandbox does not work here: {why}"),
            Style::new()
                .fg(crate::view::WARN)
                .add_modifier(Modifier::BOLD),
        ));
        out.push(Line::styled("esc close", dim()));
        return out;
    }
    let running = app.running_here();
    if running > 0 {
        out.push(Line::styled(
            format!(
                "{running} running task(s) keep {} mode until they finish.",
                name(now)
            ),
            Style::new()
                .fg(crate::view::WARN)
                .add_modifier(Modifier::BOLD),
        ));
        out.push(Line::raw(""));
    }
    for (i, text) in [
        format!("1. Yes, switch to {} mode", name(other)),
        format!("2. No, keep {} mode", name(now)),
    ]
    .into_iter()
    .enumerate()
    {
        out.push(if i == choice {
            Line::styled(
                format!("❯ {text}"),
                Style::new()
                    .fg(crate::view::ACCENT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Line::raw(format!("  {text}"))
        });
    }
    out.push(Line::styled("↑↓ choose · enter · esc keeps it", dim()));
    out
}
