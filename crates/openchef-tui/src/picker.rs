//! `/model` (R6.7d, D-045): the matrix of model and effort per effort profile (columns)
//! and Chef or runtime (rows), with the active profile and the selection strategy on
//! top. Every cell starts `auto` and shows what the router would choose.

use std::fmt::Write as _;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::{PinWire, SettingsWire};

use crate::app::{App, Cmd, Modal};

/// The matrix columns, in order.
pub const COLUMNS: [&str; 3] = ["economy", "balanced", "quality"];
const PROFILES: [&str; 6] = ["auto", "minimal", "economy", "balanced", "quality", "auto"];
const STRATEGIES: [&str; 4] = ["auto", "weighted", "ordered", "auto"];
const EFFORTS: [&str; 6] = ["auto", "low", "medium", "high", "max", "auto"];
/// Rows above the matrix: the profile and the strategy.
pub const HEAD_ROWS: usize = 2;

/// The value after `current` in a cycle whose first and last entries are `auto`.
fn next<'a>(cycle: &[&'a str], current: &str) -> &'a str {
    let at = cycle.iter().position(|v| *v == current).unwrap_or(0);
    cycle[(at + 1).min(cycle.len() - 1)]
}

/// The pin of a cell, created on first use.
fn cell<'a>(s: &'a mut SettingsWire, column: &str, target: &str) -> &'a mut PinWire {
    if let Some(i) = s
        .pins
        .iter()
        .position(|p| p.column == column && p.target == target)
    {
        return &mut s.pins[i];
    }
    s.pins.push(PinWire {
        column: column.to_owned(),
        target: target.to_owned(),
        model: None,
        effort: None,
    });
    let last = s.pins.len() - 1;
    &mut s.pins[last]
}

/// The value shown for a pinned part, or `auto → <preview>`.
#[must_use]
pub fn shown(s: &SettingsWire, column: &str, target: &str) -> (String, String) {
    let pin = s
        .pins
        .iter()
        .find(|p| p.column == column && p.target == target);
    let preview = s
        .preview
        .iter()
        .find(|p| p.column == column && p.target == target);
    let model = pin.and_then(|p| p.model.clone()).unwrap_or_else(|| {
        let resolved = preview.map_or("", |p| p.model.as_str());
        if resolved.is_empty() {
            "auto".to_owned()
        } else {
            format!("auto→{resolved}")
        }
    });
    let effort = pin.and_then(|p| p.effort.clone()).unwrap_or_else(|| {
        preview.map_or_else(|| "auto".to_owned(), |p| format!("auto→{}", p.effort))
    });
    (model, effort)
}

impl App {
    /// Opens `/model`: the matrix arrives with the next answer.
    pub(crate) fn open_models(&mut self) -> Vec<Cmd> {
        self.modal = Some(Modal::Model {
            settings: None,
            row: HEAD_ROWS,
            column: 0,
        });
        vec![Cmd::GetSettings]
    }

    /// The daemon's matrix: shown in the open picker.
    pub(crate) fn got_settings(&mut self, s: SettingsWire) {
        if let Some(Modal::Model { settings, .. }) = self.modal.as_mut() {
            *settings = Some(Box::new(s));
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn model_key(
        &mut self,
        k: KeyEvent,
        settings: Option<Box<SettingsWire>>,
        mut row: usize,
        mut column: usize,
    ) -> Vec<Cmd> {
        let Some(mut s) = settings else {
            self.modal = Some(Modal::Model {
                settings: None,
                row,
                column,
            });
            return Vec::new();
        };
        let rows = HEAD_ROWS + s.targets.len();
        let mut cmds = Vec::new();
        match k.code {
            KeyCode::Up => row = row.saturating_sub(1),
            KeyCode::Down => row = (row + 1).min(rows.saturating_sub(1)),
            KeyCode::Left if row >= HEAD_ROWS => column = column.saturating_sub(1),
            KeyCode::Right if row >= HEAD_ROWS => column = (column + 1).min(COLUMNS.len() - 1),
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if row == 0 => {
                let now = s.profile.clone().unwrap_or_else(|| "auto".to_owned());
                let v = next(&PROFILES, &now);
                s.profile = (v != "auto").then(|| v.to_owned());
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if row == 1 => {
                let now = s.strategy.clone().unwrap_or_else(|| "auto".to_owned());
                let v = next(&STRATEGIES, &now);
                s.strategy = (v != "auto").then(|| v.to_owned());
            }
            KeyCode::Char('m') if row >= HEAD_ROWS => {
                let i = row - HEAD_ROWS;
                let target = s.targets[i].clone();
                let mut cycle = vec!["auto".to_owned()];
                cycle.extend(s.models.get(i).cloned().unwrap_or_default());
                cycle.push("auto".to_owned());
                let pin = cell(&mut s, COLUMNS[column], &target);
                let now = pin.model.clone().unwrap_or_else(|| "auto".to_owned());
                let at = cycle.iter().position(|v| *v == now).unwrap_or(0);
                let v = &cycle[(at + 1).min(cycle.len() - 1)];
                pin.model = (v != "auto").then(|| v.clone());
            }
            KeyCode::Char('e') if row >= HEAD_ROWS => {
                let target = s.targets[row - HEAD_ROWS].clone();
                let pin = cell(&mut s, COLUMNS[column], &target);
                let now = pin.effort.clone().unwrap_or_else(|| "auto".to_owned());
                let v = next(&EFFORTS, &now);
                pin.effort = (v != "auto").then(|| v.to_owned());
            }
            KeyCode::Enter => {
                cmds.push(Cmd::SetSettings {
                    settings: s.clone(),
                    persist: false,
                });
                self.notice = Some("models: applied until the daemon stops".to_owned());
            }
            KeyCode::Char('s') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                cmds.push(Cmd::SetSettings {
                    settings: s.clone(),
                    persist: true,
                });
                self.notice = Some("models: applied and saved to config.toml".to_owned());
            }
            _ => {}
        }
        s.pins.retain(|p| p.model.is_some() || p.effort.is_some());
        self.modal = Some(Modal::Model {
            settings: Some(s),
            row,
            column,
        });
        cmds
    }
}

/// The picker as lines, the selected row and cell marked with `›` and `[…]`.
#[must_use]
pub fn lines(s: Option<&SettingsWire>, row: usize, column: usize) -> Vec<String> {
    let Some(s) = s else {
        return vec!["reading the matrix…".to_owned()];
    };
    let mark = |r: usize| if r == row { "›" } else { " " };
    let mut out = vec![
        format!(
            "{} profile    {}   (←→ change)",
            mark(0),
            s.profile.as_deref().unwrap_or("auto (each pool's own)")
        ),
        format!(
            "{} selection  {}",
            mark(1),
            s.strategy.as_deref().unwrap_or("auto")
        ),
        String::new(),
        format!(
            "  {:<9}{:<26}{:<26}{:<26}",
            "", COLUMNS[0], COLUMNS[1], COLUMNS[2]
        ),
    ];
    for (i, target) in s.targets.iter().enumerate() {
        let r = HEAD_ROWS + i;
        let mut line = format!("{} {target:<9}", mark(r));
        for (c, col) in COLUMNS.iter().enumerate() {
            let (model, effort) = shown(s, col, target);
            let text = format!("{model} · {effort}");
            let text = if r == row && c == column {
                format!("[{text}]")
            } else {
                format!(" {text} ")
            };
            let _w = write!(line, "{text:<26}"); // writing to a String cannot fail
        }
        out.push(line);
    }
    out.push(String::new());
    out.push(
        "↑↓ row · ←→ column · m model · e effort · enter apply · ctrl+s save · esc close"
            .to_owned(),
    );
    out
}
