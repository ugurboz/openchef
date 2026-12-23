//! `/settings` (R7.O6): the office's values in `config.toml` (every pool's session
//! limit and how Chef works), changed with ←→ and saved into the file in place. The
//! daemon then reloads the file (#148, D-071); a value it cannot change live applies
//! after `openchef daemon stop`, and the notice names it.

use crossterm::event::{KeyCode, KeyEvent};
use openchef_api::{ConfigWire, ReloadWire};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};

/// The highest reserve `/settings` offers: the configuration refuses half or more.
const RESERVE_MAX: u32 = 49;
/// The longest overrule window `/settings` offers: a hold of more than a few seconds
/// only slows Chef down (D-068).
const OVERRULE_MAX: u32 = 10;
/// The label `openchef init` uses too (R7.O5): keep the two the same.
pub const RESERVE_LABEL: &str = "Chef's reserve — the share of Chef's CLI quota kept for Chef";

/// One row of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// The pool at this index: `max_concurrent`.
    Pool(usize),
    /// Chef's model: set in `/model`.
    Model,
    AutoStart,
    Merge,
    Reserve,
    SpareBelow,
    /// `[chef] overrule_window` (D-068).
    Overrule,
    /// Read-only: only `/sandbox` changes it, after a confirmation (D-067).
    Sandbox,
}

fn rows(c: &ConfigWire) -> Vec<Row> {
    let mut rows: Vec<Row> = (0..c.pools.len()).map(Row::Pool).collect();
    rows.extend([
        Row::Model,
        Row::AutoStart,
        Row::Merge,
        Row::Reserve,
        Row::SpareBelow,
        Row::Overrule,
        Row::Sandbox,
    ]);
    rows
}

/// `p` moved by `step` percentage points, kept within `0..=max`.
fn stepped(p: u32, step: i32, max: u32) -> u32 {
    let moved = i64::from(p) + i64::from(step);
    u32::try_from(moved.clamp(0, i64::from(max))).unwrap_or(0)
}

/// The label and the value shown for `row`.
fn shown(c: &ConfigWire, row: Row) -> (String, String) {
    match row {
        Row::Pool(i) => {
            let p = &c.pools[i];
            (
                format!("{}: sessions at once", p.pool),
                p.max_concurrent.to_string(),
            )
        }
        Row::Model => ("Chef's model".into(), "set in /model (enter)".into()),
        Row::AutoStart => (
            "Chef starts work once you approve a plan".into(),
            if c.auto_start { "on" } else { "off" }.into(),
        ),
        Row::Merge => ("Chef merges finished work".into(), {
            if c.merge == "ask" {
                "asks you first"
            } else {
                "by itself"
            }
            .into()
        }),
        Row::Reserve => (RESERVE_LABEL.into(), format!("{} %", c.reserve_percent)),
        Row::SpareBelow => (
            "Workers ease off Chef's CLI below".into(),
            format!("{} % left", c.spare_below_percent),
        ),
        Row::Overrule => ("Time to stop what Chef allows".into(), {
            match c.overrule_window {
                0 => "off".into(),
                s => format!("{s} s"),
            }
        }),
        Row::Sandbox => (
            "New tasks run in".into(),
            format!(
                "{} mode — change with /sandbox",
                crate::sandbox::name(c.sandbox)
            ),
        ),
    }
}

/// `c` with `row` moved one step (`forward` is →).
fn change(c: &mut ConfigWire, row: Row, forward: bool) {
    let step = if forward { 1 } else { -1 };
    match row {
        Row::Pool(i) => {
            let n = &mut c.pools[i].max_concurrent;
            *n = if forward {
                n.saturating_add(1)
            } else {
                n.saturating_sub(1).max(1)
            };
        }
        Row::Model | Row::Sandbox => {}
        Row::AutoStart => c.auto_start = !c.auto_start,
        Row::Merge => {
            c.merge = if c.merge == "ask" { "auto" } else { "ask" }.into();
        }
        Row::Reserve => c.reserve_percent = stepped(c.reserve_percent, step, RESERVE_MAX),
        Row::SpareBelow => c.spare_below_percent = stepped(c.spare_below_percent, 5 * step, 100),
        Row::Overrule => c.overrule_window = stepped(c.overrule_window, step, OVERRULE_MAX),
    }
}

impl App {
    /// Opens `/settings`: the values arrive with the next answer.
    pub(crate) fn open_settings(&mut self) -> Vec<Cmd> {
        self.modal = Some(Modal::Settings {
            values: None,
            row: 0,
        });
        vec![Cmd::GetConfig]
    }

    /// The file's values: shown in the open screen.
    pub(crate) fn got_config(&mut self, c: ConfigWire) -> Vec<Cmd> {
        self.sandbox = c.sandbox;
        self.cli_switches.clone_from(&c.clis);
        if let Some(Modal::Settings { values, .. }) = self.modal.as_mut() {
            *values = Some(Box::new(c));
        }
        Vec::new()
    }

    /// `config.toml` could not be read. `/settings` would wait for values that never
    /// come, so it closes and the reasons open in full, one per line (#483); for the
    /// quick panel's refresh the reason is the notice, as before.
    pub(crate) fn config_failed(&mut self, why: &str) -> Vec<Cmd> {
        // A popup does not wrap: long reasons break between words, under their `- `.
        const WIDE: usize = 72;
        if !matches!(self.modal, Some(Modal::Settings { values: None, .. })) {
            self.notice = Some(why.to_owned());
            return Vec::new();
        }
        self.modal = None;
        let mut lines: Vec<String> = Vec::new();
        for line in why.lines() {
            let body = line.trim_start().trim_start_matches("- ");
            let lead = line.len() - body.len();
            let parts = crate::quick::words_within(body, WIDE.saturating_sub(lead));
            if parts.is_empty() {
                lines.push(line.to_owned());
            }
            for (i, part) in parts.into_iter().enumerate() {
                let pad = if i == 0 { &line[..lead] } else { "" };
                lines.push(format!("{pad:lead$}{part}"));
            }
        }
        lines.extend([
            String::new(),
            "Fix the file (openchef doctor lists it too), then open /settings again.".into(),
        ]);
        self.popup = Some(crate::app::Popup {
            title: "/settings — config.toml cannot be read".into(),
            lines,
            diff: false,
            scroll: 0,
        });
        Vec::new()
    }

    /// The save landed in `config.toml`; the notice says what the reload applied.
    pub(crate) fn config_saved(
        &mut self,
        c: ConfigWire,
        reload: Result<ReloadWire, String>,
    ) -> Vec<Cmd> {
        let switched = c.clis.iter().find(|now| {
            self.cli_switches
                .iter()
                .any(|was| was.cli == now.cli && was.on != now.on)
        });
        self.notice = Some(match reload {
            Ok(r) if r.restart.is_empty() && switched.is_some_and(|s| !s.on) => {
                let cli = switched.map_or("", |s| s.cli.as_str());
                format!("{cli} is off: it gets no new work; what runs on it finishes")
            }
            Ok(r) if r.restart.is_empty() && switched.is_some() => {
                let cli = switched.map_or("", |s| s.cli.as_str());
                format!("{cli} is on again")
            }
            Ok(r) if r.restart.is_empty() => "settings: saved and applied".into(),
            Ok(r) => format!(
                "settings: saved · {} apply after openchef daemon stop",
                r.restart.join(", ")
            ),
            Err(e) => format!(
                "settings: saved to config.toml, not applied ({e}) · apply after openchef daemon stop"
            ),
        });
        self.got_config(c)
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn settings_key(
        &mut self,
        k: KeyEvent,
        values: Option<Box<ConfigWire>>,
        mut row: usize,
    ) -> Vec<Cmd> {
        let Some(mut c) = values else {
            self.modal = Some(Modal::Settings { values: None, row });
            return Vec::new();
        };
        let all = rows(&c);
        let here = all.get(row).copied().unwrap_or(Row::Model);
        match k.code {
            KeyCode::Up => row = row.saturating_sub(1),
            KeyCode::Down => row = (row + 1).min(all.len() - 1),
            KeyCode::Left => change(&mut c, here, false),
            KeyCode::Right | KeyCode::Char(' ') => change(&mut c, here, true),
            KeyCode::Enter if here == Row::Model => return self.open_models(),
            KeyCode::Enter if here == Row::Sandbox => return self.open_sandbox(),
            // `s` too: some terminals keep ctrl+s for themselves (R6.6).
            KeyCode::Enter | KeyCode::Char('s') => {
                self.notice = Some("settings: saving…".into());
                let cmd = Cmd::SetConfig(c.clone());
                self.modal = Some(Modal::Settings {
                    values: Some(c),
                    row,
                });
                return vec![cmd];
            }
            _ => {}
        }
        self.modal = Some(Modal::Settings {
            values: Some(c),
            row,
        });
        Vec::new()
    }
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn accent() -> Style {
    Style::new().fg(crate::view::ACCENT)
}

/// The screen: one row per setting, the selected one marked with `›`.
#[must_use]
pub fn lines(c: Option<&ConfigWire>, row: usize, room: usize) -> Vec<Line<'static>> {
    let Some(c) = c else {
        return vec![Line::styled(" reading config.toml…", dim())];
    };
    let all = rows(c);
    let mut texts: Vec<(String, String)> = all.iter().map(|r| shown(c, *r)).collect();
    let widest = |t: &[(String, String)], pick: fn(&(String, String)) -> &String| {
        t.iter().map(|x| pick(x).chars().count()).max().unwrap_or(0)
    };
    // `›` and the gaps take 7 columns. A narrow box keeps what comes before ` — `:
    // the value stays whole (#152, D-067).
    if widest(&texts, |x| &x.0) + widest(&texts, |x| &x.1) + 7 > room {
        for (label, value) in &mut texts {
            for text in [label, value] {
                if let Some((short, _)) = text.split_once(" — ") {
                    *text = short.to_owned();
                }
            }
        }
    }
    let width = widest(&texts, |x| &x.0);
    let mut out = vec![Line::raw("")];
    for (i, r) in all.iter().enumerate() {
        if *r == Row::Model {
            // The pools' limits, then how Chef works.
            out.push(Line::raw(""));
        }
        let (label, value) = &texts[i];
        let label = format!("{label:<width$}");
        out.push(if i == row {
            Line::from(vec![
                Span::styled(" › ", accent()),
                Span::styled(label, accent().add_modifier(Modifier::BOLD)),
                Span::raw("  "),
                Span::styled(
                    format!(" {value} "),
                    accent().add_modifier(Modifier::BOLD | Modifier::REVERSED),
                ),
            ])
        } else {
            Line::from(vec![
                Span::raw("   "),
                Span::raw(label),
                Span::raw("  "),
                Span::raw(format!(" {value} ")),
            ])
        });
    }
    out.push(Line::raw(""));
    out.push(Line::styled(
        "   ↑↓ row · ←→ change · enter save · esc close",
        dim(),
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::stepped;

    #[test]
    fn shares_step_within_range() {
        assert_eq!(stepped(20, 1, 49), 21);
        assert_eq!(stepped(49, 1, 49), 49, "49 % at most");
        assert_eq!(stepped(0, -1, 49), 0, "0 % at least");
        assert_eq!(stepped(40, -5, 100), 35);
    }
}
