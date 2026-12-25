//! `/quick` and `ctrl+s` (#383): the settings people change often in one panel, as
//! Claude Code's model picker works: ↑↓ move between rows, ←→ change the value, and the
//! value applies at once. Each row explains its current value (architecture §7.4).
//! The commands (`/away`, `/sandbox`, `/agent`, shift+tab, `ctrl+t`, `/importance`,
//! `/model`) stay as shortcuts; Chef's row has no command of its own (`chef/set`).

use crossterm::event::KeyCode;
use openchef_api::{AwayWire, SettingsWire};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal, PERMISSION_CYCLE};

/// A row of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// The away switch (D-079).
    Away,
    /// Sandbox mode for new tasks (D-067).
    Sandbox,
    /// The runtime Chef runs on, or `auto` (`chef/set`).
    Chef,
    /// The agent new tasks are pinned to, or `auto`.
    Agent,
    /// The permission mode of new tasks.
    Permissions,
    /// The workspace mode of new pipelines.
    Mode,
    /// The importance floor of new tasks.
    Importance,
    /// `[models] profile`: how much thinking the quota pays for.
    Profile,
}

/// The rows, top to bottom.
pub const ROWS: [Row; 8] = [
    Row::Away,
    Row::Sandbox,
    Row::Chef,
    Row::Agent,
    Row::Permissions,
    Row::Mode,
    Row::Importance,
    Row::Profile,
];

const MODES: [&str; 2] = ["isolated", "team"];
/// A floor of `low` is no floor, so the panel offers `auto` instead.
const IMPORTANCE: [&str; 4] = ["auto", "normal", "high", "critical"];
const PROFILES: [&str; 5] = ["auto", "minimal", "economy", "balanced", "quality"];

/// Width of the label column, then of the value column.
const LABEL: usize = 13;
const VALUE: usize = 17;

impl Row {
    /// The row's label, as the panel shows it.
    #[must_use]
    pub const fn label_text(self) -> &'static str {
        self.label()
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Away => "Away",
            Self::Sandbox => "Sandbox",
            Self::Chef => "Chef",
            Self::Agent => "Agent",
            Self::Permissions => "Permissions",
            Self::Mode => "Steps",
            Self::Importance => "Importance",
            Self::Profile => "Profile",
        }
    }
}

/// The value after (`forward`) or before `now` in `cycle`, wrapping; a value not in
/// the cycle moves to its first entry.
pub(crate) fn step<'a>(cycle: &[&'a str], now: &str, forward: bool) -> &'a str {
    let len = cycle.len();
    let next = match cycle.iter().position(|v| *v == now) {
        None => 0,
        Some(at) if forward => (at + 1) % len,
        Some(at) => (at + len - 1) % len,
    };
    cycle.get(next).copied().unwrap_or_default()
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// A row's value as the panel shows it.
#[must_use]
pub fn value(app: &App, row: Row, settings: Option<&SettingsWire>) -> String {
    match row {
        Row::Away => on_off(app.away.is_some_and(|w| w.on)).to_owned(),
        Row::Sandbox if !app.sandbox && app.away_sandbox() => "on (away)".to_owned(),
        Row::Sandbox => on_off(app.sandbox).to_owned(),
        Row::Chef => app
            .chef
            .as_ref()
            .and_then(|c| c.chosen.clone())
            .unwrap_or_else(|| "auto".into()),
        Row::Agent => app.options.agent.clone().unwrap_or_else(|| "auto".into()),
        Row::Permissions => app.permissions().to_owned(),
        Row::Mode => app.mode().to_owned(),
        Row::Importance => app
            .options
            .importance
            .clone()
            .unwrap_or_else(|| "auto".into()),
        Row::Profile => settings.map_or_else(
            || "…".to_owned(),
            |s| s.profile.clone().unwrap_or_else(|| "auto".into()),
        ),
    }
}

/// The meaning of a chosen runtime, marked when its pool cannot take Chef now or runs
/// low (#383): the choice stays, and Chef moves once the runtime is back.
fn chef_choice(app: &App, chosen: &str, now: &str) -> String {
    let quota = app
        .chef
        .as_ref()
        .and_then(|c| c.runtimes.iter().find(|r| r.runtime == chosen));
    match quota {
        Some(r) if !r.ready => {
            let why = if app.cli_on(chosen) == Some(false) {
                "⊘ turned off in /clis"
            } else if r.health == "exhausted" {
                "⊘ out of quota"
            } else {
                "⊘ cannot run now"
            };
            let back = crate::side::countdown(app.now, r.back_at);
            let back = if back.is_empty() {
                String::new()
            } else {
                format!(" · back in {back}")
            };
            // The choice is kept: Chef stays where it is and moves once the runtime can.
            let stays = app
                .chef
                .as_ref()
                .and_then(|c| c.agent.as_deref())
                .map_or_else(String::new, |a| format!(" · Chef stays on {a} till then"));
            format!("{why}{back}{stays}")
        }
        Some(r) if r.health == "red" => {
            let used = r.used.map_or_else(String::new, |u| format!(" {u} % used"));
            format!("⚠{used} · Chef moves to {chosen} at its next turn{now}")
        }
        Some(_) | None => format!("Chef moves to {chosen} at its next turn{now}"),
    }
}

/// What a row's value means, from the tables of architecture §7.4 and §8.1.
#[must_use]
pub fn about(app: &App, row: Row, value: &str) -> String {
    let text = match (row, value) {
        (Row::Chef, chosen) => {
            // The move happens at Chef's next turn, so say what it runs on now.
            let now = app.chef.as_ref().and_then(|c| c.agent.as_deref());
            let now = now.map_or_else(String::new, |a| format!(" · now {a}"));
            return if chosen == "auto" {
                format!("the router picks Chef's agent{now}")
            } else {
                chef_choice(app, chosen, &now)
            };
        }
        (Row::Away, "on") => "you are away: nothing asks you, Chef decides",
        (Row::Away, _) => "you are here: requests come to you",
        (Row::Sandbox, "on") => "new tasks start in the OS sandbox",
        (Row::Sandbox, "on (away)") => "new tasks start in the OS sandbox while you are away",
        (Row::Sandbox, _) => "new tasks run on the host, as your rules allow",
        (Row::Agent, "auto") => "OpenChef routes each step to the best ready agent",
        (Row::Agent, name) => return format!("new tasks go to {name}"),
        (Row::Permissions, "manual") => "agents ask before edits and commands",
        (Row::Permissions, "acceptEdits") => "edits in the task's worktree pass; commands ask",
        (Row::Permissions, "plan") => "you see the plan first; nothing changes until you approve",
        (Row::Permissions, "auto") => "routine requests pass on their own; risky ones ask",
        (Row::Permissions, _) => "as set; shift+tab cycles the usual modes",
        (Row::Mode, "team") => {
            "independent steps side by side, each in its own copy, merged one at a time"
        }
        (Row::Mode, _) => "one copy of the project per task, its steps one after another",
        (Row::Importance, "auto") => "the planner picks per step; sensitive files at least high",
        (Row::Importance, "low") => "fast or standard models · low effort · no review",
        (Row::Importance, "normal") => {
            "standard or strongest models · medium effort · 1 reviewer from another provider"
        }
        (Row::Importance, "high") => {
            "strongest models · high effort · 1 reviewer from another provider"
        }
        (Row::Importance, _) => {
            "strongest models · high effort · 1 strongest reviewer from another provider · highlighted"
        }
        (Row::Profile, "auto") => "starts by plan (economy on entry plans), then follows the quota",
        (Row::Profile, "minimal") => "least thinking: the cheapest runs for a tight quota",
        (Row::Profile, "economy") => "less thinking, more work per quota",
        (Row::Profile, "balanced") => "the effort importance asks for",
        (Row::Profile, "quality") => "more thinking; the quota goes faster",
        (Row::Profile, _) => "reading the profile…",
    };
    text.to_owned()
}

impl App {
    /// Opens the panel; the profile and the sandbox mode are read again.
    pub(crate) fn open_quick(&mut self) -> Vec<Cmd> {
        self.open_quick_at("")
    }

    /// The panel with the row labelled `label` selected (the first when none is).
    pub(crate) fn open_quick_at(&mut self, label: &str) -> Vec<Cmd> {
        let row = ROWS.iter().position(|r| r.label() == label).unwrap_or(0);
        self.modal = Some(Modal::Quick {
            row,
            settings: None,
        });
        vec![Cmd::GetSettings, Cmd::GetConfig, Cmd::Away, Cmd::Chef]
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn quick_key(
        &mut self,
        k: KeyCode,
        mut row: usize,
        settings: Option<Box<SettingsWire>>,
    ) -> Vec<Cmd> {
        let mut settings = settings;
        let cmds = match k {
            KeyCode::Up => {
                row = row.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Down => {
                row = (row + 1).min(ROWS.len() - 1);
                Vec::new()
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                let forward = k != KeyCode::Left;
                let Some(&r) = ROWS.get(row) else {
                    return Vec::new();
                };
                if r == Row::Sandbox && self.sandbox {
                    // Leaving the sandbox keeps its confirmation (D-067).
                    return self.open_sandbox();
                }
                self.change(r, forward, settings.as_deref_mut())
            }
            KeyCode::Enter => return Vec::new(),
            _ => Vec::new(),
        };
        self.modal = Some(Modal::Quick { row, settings });
        cmds
    }

    /// Changes `row` one step; the panel shows the new value at once.
    fn change(&mut self, row: Row, forward: bool, settings: Option<&mut SettingsWire>) -> Vec<Cmd> {
        let now = value(self, row, settings.as_deref());
        match row {
            Row::Away => vec![Cmd::SetAway(AwayWire {
                on: now != "on",
                sandbox: true,
            })],
            Row::Sandbox => vec![Cmd::SetSandbox(true)],
            Row::Chef => {
                // The runtimes are the matrix's rows after `chef`; until it is read
                // there is nothing to choose from.
                let Some(s) = settings else {
                    return Vec::new();
                };
                let mut cycle = vec!["auto"];
                cycle.extend(
                    s.targets
                        .iter()
                        .map(String::as_str)
                        .filter(|t| *t != "chef"),
                );
                let next = step(&cycle, &now, forward);
                let runtime = (next != "auto").then(|| next.to_owned());
                // Shown at once; the daemon's answer replaces it.
                if let Some(c) = &mut self.chef {
                    c.chosen.clone_from(&runtime);
                }
                vec![Cmd::SetChef(runtime)]
            }
            Row::Agent => {
                let mut cycle = vec!["auto"];
                cycle.extend(self.agent_names.iter().map(String::as_str));
                let next = step(&cycle, &now, forward).to_owned();
                self.options.agent = (next != "auto").then_some(next);
                Vec::new()
            }
            Row::Permissions => {
                self.options.permissions = Some(step(&PERMISSION_CYCLE, &now, forward).to_owned());
                Vec::new()
            }
            Row::Mode => {
                self.options.mode = Some(step(&MODES, &now, forward).to_owned());
                Vec::new()
            }
            Row::Importance => {
                let next = step(&IMPORTANCE, &now, forward);
                self.options.importance = (next != "auto").then(|| next.to_owned());
                Vec::new()
            }
            Row::Profile => {
                // Until the matrix is read there is nothing to write back.
                let Some(s) = settings else {
                    return Vec::new();
                };
                let next = step(&PROFILES, &now, forward);
                s.profile = (next != "auto").then(|| next.to_owned());
                // Written to `[models] profile` and applied live (D-071).
                vec![Cmd::SetSettings {
                    settings: Box::new(s.clone()),
                    persist: true,
                }]
            }
        }
    }
}

/// The panel's rows for a box `width` columns wide inside: label, `‹ value ›` and what
/// it means. A meaning too long for its row is cut with `…`, except the selected row's,
/// which continues under its value.
#[must_use]
pub fn lines(
    app: &App,
    selected: usize,
    settings: Option<&SettingsWire>,
    width: usize,
) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut out = Vec::new();
    for (i, row) in ROWS.iter().enumerate() {
        let v = value(app, *row, settings);
        let text = about(app, *row, &v);
        // A runtime running low is a warning, not a note (#475).
        let dim = if text.starts_with('⚠') {
            Style::new().fg(Color::Red)
        } else {
            dim
        };
        let chosen = i == selected;
        let (mark, label_style) = if chosen {
            (
                "❯ ",
                Style::new()
                    .fg(crate::view::ACCENT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            ("  ", Style::new())
        };
        let head = format!(
            "{mark}{:<LABEL$}{:<VALUE$}",
            row.label(),
            format!(
                "‹ {} ›",
                if *row == Row::Mode {
                    crate::footer::mode_words(&v)
                } else {
                    &v
                }
            )
        );
        let room = width.saturating_sub(head.chars().count());
        let mut spans = vec![Span::styled(head, label_style)];
        if text.chars().count() <= room {
            spans.push(Span::styled(text, dim));
            out.push(Line::from(spans));
        } else if chosen {
            // The selected row explains itself in full, under its value; the others stay
            // one line each so every row fits a small terminal.
            out.push(Line::from(spans));
            let indent = 2 + LABEL;
            for part in words_within(&text, width.saturating_sub(indent)) {
                out.push(Line::styled(format!("{:indent$}{part}", ""), dim));
            }
        } else {
            spans.push(Span::styled(
                crate::transcript::first_line(&text, room),
                dim,
            ));
            out.push(Line::from(spans));
        }
    }
    out
}

/// `text` in lines of at most `width` characters, broken between words.
pub(crate) fn words_within(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split(' ') {
        match out.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => out.push(word.to_owned()),
        }
    }
    out
}
