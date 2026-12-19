//! `/model` (R6.7d, D-045): the matrix of model and effort per effort profile (columns)
//! and Chef or runtime (rows), with the active profile and the selection strategy on
//! top. Every cell starts `auto` and shows what the router would choose.

use crossterm::event::{KeyCode, KeyEvent};
use openchef_api::{PinWire, SettingsWire};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};

/// The matrix columns, in order.
pub const COLUMNS: [&str; 3] = ["economy", "balanced", "quality"];
const PROFILES: [&str; 6] = ["auto", "minimal", "economy", "balanced", "quality", "auto"];
const STRATEGIES: [&str; 4] = ["auto", "weighted", "ordered", "auto"];
const EFFORTS: [&str; 6] = ["auto", "low", "medium", "high", "max", "auto"];
/// The daemon's effort for a cell no agent can take: since D-097 a pin is consent to
/// any tier, so only a model no agent runs (#502).
const NONE_ELIGIBLE: &str = "none eligible";
/// How such a cell shows: it fits the effort column; the legend says why.
const BLOCKED: &str = "⊘";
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

/// One part of a cell: the value, and whether the user pinned it (else OpenChef
/// chooses, and the value is what it would choose now).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// The model or effort; `default` (the CLI's own model) or `—` when nothing
    /// resolves.
    pub value: String,
    /// Set by the user rather than `auto`.
    pub pinned: bool,
}

/// The model and effort shown for one cell.
#[must_use]
pub fn shown(s: &SettingsWire, column: &str, target: &str) -> (Part, Part) {
    let pin = s
        .pins
        .iter()
        .find(|p| p.column == column && p.target == target);
    let preview = s
        .preview
        .iter()
        .find(|p| p.column == column && p.target == target);
    let part = |pinned: Option<String>, resolved: Option<&str>, none: &str| match pinned {
        Some(value) => Part {
            value,
            pinned: true,
        },
        None => Part {
            value: resolved
                .filter(|r| !r.is_empty())
                .map_or_else(|| none.to_owned(), str::to_owned),
            pinned: false,
        },
    };
    (
        // An agent without a model runs its CLI's own default.
        part(
            pin.and_then(|p| p.model.clone()),
            preview.map(|p| p.model.as_str()),
            "default",
        ),
        part(
            pin.and_then(|p| p.effort.clone()),
            preview
                .map(|p| p.effort.as_str())
                .map(|e| if e == NONE_ELIGIBLE { BLOCKED } else { e }),
            "—",
        ),
    )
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
    pub(crate) fn got_settings(&mut self, s: SettingsWire) -> Vec<Cmd> {
        match self.modal.as_mut() {
            Some(Modal::Model { settings, .. } | Modal::Quick { settings, .. }) => {
                *settings = Some(Box::new(s));
            }
            Some(
                Modal::Approvals { .. }
                | Modal::Resume { .. }
                | Modal::Projects { .. }
                | Modal::Settings { .. }
                | Modal::Sandbox { .. }
                | Modal::Away { .. }
                | Modal::Menu { .. }
                | Modal::Plan { .. },
            )
            | None => {}
        }
        Vec::new()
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
            // `s` too: some terminals keep ctrl+s for themselves (R6.6).
            KeyCode::Char('s') => {
                cmds.push(Cmd::SetSettings {
                    settings: s.clone(),
                    persist: true,
                });
                self.notice = Some("models: applied and saved to config.toml".to_owned());
            }
            _ => {}
        }
        if matches!(k.code, KeyCode::Char('m' | 'e')) && row >= HEAD_ROWS {
            // The daemon's preview was for the old pin; the next answer brings the new one.
            let target = &s.targets[row - HEAD_ROWS];
            s.preview
                .retain(|p| !(p.column == COLUMNS[column] && p.target == *target));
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

/// Width of the row labels.
const LABEL: usize = 11;
/// Width of a model, then of an effort, inside a column.
const MODEL_W: usize = 9;
const EFFORT_W: usize = 8;
/// Width of one profile column.
const COLUMN_W: usize = MODEL_W + EFFORT_W + 3;

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn accent() -> Style {
    Style::new().fg(crate::view::ACCENT)
}

/// A row's label, `›` and accent when selected.
fn label(text: &str, selected: bool) -> Vec<Span<'static>> {
    if selected {
        vec![
            Span::styled(" › ", accent()),
            Span::styled(
                format!("{text:<LABEL$}"),
                accent().add_modifier(Modifier::BOLD),
            ),
        ]
    } else {
        vec![Span::raw("   "), Span::raw(format!("{text:<LABEL$}"))]
    }
}

/// A choice row: every option, the current one marked; ←→ changes it when selected.
fn choices(
    name: &str,
    options: &[&str],
    current: &str,
    selected: bool,
    note: &str,
) -> Line<'static> {
    let mut spans = label(name, selected);
    for o in options {
        let style = if *o == current {
            accent().add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            dim()
        };
        spans.push(Span::styled(format!(" {o} "), style));
        spans.push(Span::raw(" "));
    }
    if !note.is_empty() {
        spans.push(Span::styled(format!("  {note}"), dim()));
    }
    Line::from(spans)
}

/// One part of a cell: a pin bright, an `auto` choice dim.
fn part(p: &Part, width: usize, selected: bool) -> Span<'static> {
    let text = format!("{:<width$}", p.value);
    if p.value == BLOCKED {
        let red = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
        return Span::styled(
            text,
            if selected {
                red.add_modifier(Modifier::REVERSED)
            } else {
                red
            },
        );
    }
    let style = match (p.pinned, selected) {
        (true, true) => accent().add_modifier(Modifier::BOLD | Modifier::REVERSED),
        (false, true) => Style::new().add_modifier(Modifier::REVERSED),
        (true, false) => accent().add_modifier(Modifier::BOLD),
        (false, false) => dim(),
    };
    Span::styled(text, style)
}

/// The picker: the profile and selection as choices, then one row per Chef and runtime
/// with model and effort under each profile. `auto` values are dim (what OpenChef would
/// pick now), pins bright; the selected cell is reversed.
#[must_use]
pub fn lines(s: Option<&SettingsWire>, row: usize, column: usize) -> Vec<Line<'static>> {
    let Some(s) = s else {
        return vec![Line::styled(" reading the matrix…", dim())];
    };
    let profile = s.profile.as_deref().unwrap_or("auto");
    let strategy = s.strategy.as_deref().unwrap_or("auto");
    let mut out = vec![
        Line::raw(""),
        choices(
            "profile",
            &PROFILES[..PROFILES.len() - 1],
            profile,
            row == 0,
            if profile == "auto" {
                // Short enough for 80 columns (#502).
                "per pool"
            } else {
                ""
            },
        ),
        choices(
            "selection",
            &STRATEGIES[..STRATEGIES.len() - 1],
            strategy,
            row == 1,
            "",
        ),
        Line::raw(""),
    ];
    let pad = " ".repeat(LABEL + 3);
    let mut heads = vec![Span::raw(pad.clone())];
    let mut subs = vec![Span::raw(pad)];
    for (c, col) in COLUMNS.iter().enumerate() {
        let active = *col == profile;
        let style = if active || (row >= HEAD_ROWS && c == column) {
            accent().add_modifier(Modifier::BOLD)
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };
        let name = if active {
            format!("{col} ●")
        } else {
            (*col).to_owned()
        };
        heads.push(Span::styled(format!("{name:<COLUMN_W$}"), style));
        subs.push(Span::styled(
            format!("{:<MODEL_W$} {:<EFFORT_W$}  ", "model", "effort"),
            dim(),
        ));
    }
    out.push(Line::from(heads));
    out.push(Line::from(subs));
    for (i, target) in s.targets.iter().enumerate() {
        let r = HEAD_ROWS + i;
        if i == 1 && s.targets.first().is_some_and(|t| t == "chef") {
            // Chef supervises the others: set apart from the runtimes.
            out.push(Line::styled(
                format!("   {}", "┄".repeat(LABEL + COLUMN_W * COLUMNS.len())),
                dim(),
            ));
        }
        let mut spans = label(target, r == row);
        for (c, col) in COLUMNS.iter().enumerate() {
            let (model, effort) = shown(s, col, target);
            let here = r == row && c == column;
            spans.push(part(&model, MODEL_W, here));
            spans.push(Span::raw(" "));
            spans.push(part(&effort, EFFORT_W, here));
            spans.push(Span::raw("  "));
        }
        out.push(Line::from(spans));
    }
    let blocked = s
        .targets
        .iter()
        .any(|t| COLUMNS.iter().any(|c| shown(s, c, t).1.value == BLOCKED));
    if blocked {
        out.push(Line::from(vec![
            Span::styled(format!("   {BLOCKED}"), Style::new().fg(Color::Red)),
            Span::raw(" = no agent here runs this model: nothing can start on it"),
        ]));
    } else {
        // The legend takes the blank line, so the box stays as tall at 24 rows (#502).
        out.push(Line::raw(""));
    }
    out.push(Line::from(vec![
        Span::raw("   "),
        Span::styled("dim", dim()),
        Span::raw(" = auto, OpenChef chooses   "),
        Span::styled("bright", accent().add_modifier(Modifier::BOLD)),
        Span::raw(" = your pin"),
    ]));
    out.push(Line::styled(
        "   ↑↓ row · ←→ column · m model · e effort · enter apply · s save · esc close",
        dim(),
    ));
    out
}
