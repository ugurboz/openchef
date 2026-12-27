//! `/model` (R6.7d, D-045): the matrix of model and effort per effort profile (columns)
//! and Chef or runtime (rows), with the active profile and the selection strategy on
//! top. Every cell starts `auto` and shows what the router would choose.

use crossterm::event::{KeyCode, KeyEvent};
use openchef_api::{LIST_READING, ListingWire, PinWire, SettingsWire};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};
use crate::quick::step;

/// The matrix columns, in order.
pub const COLUMNS: [&str; 3] = ["economy", "balanced", "quality"];
const PROFILES: [&str; 5] = ["auto", "minimal", "economy", "balanced", "quality"];
const STRATEGIES: [&str; 3] = ["auto", "weighted", "ordered"];
const EFFORTS: [&str; 5] = ["auto", "low", "medium", "high", "max"];
/// Marks the column a row runs in now.
const IN_USE: &str = "● ";
/// The daemon's effort for a cell no agent can take: since D-097 a pin is consent to
/// any tier, so only a model no agent runs (#502).
const NONE_ELIGIBLE: &str = "none eligible";
/// How such a cell shows: it fits the effort column; the legend says why.
const BLOCKED: &str = "⊘";
/// Rows above the matrix: the profile and the strategy.
pub const HEAD_ROWS: usize = 2;

/// `now` moved one step in `cycle`, whose `auto` is no choice of the user's.
fn stepped(cycle: &[&str], now: Option<&str>, forward: bool) -> Option<String> {
    let v = step(cycle, now.unwrap_or("auto"), forward);
    (v != "auto").then(|| v.to_owned())
}

/// Whether both hold the same choices of the user; what the daemon adds is left out.
fn same_choices(a: &SettingsWire, b: &SettingsWire) -> bool {
    let pins = |s: &SettingsWire| {
        let mut p: Vec<_> = s
            .pins
            .iter()
            .map(|p| {
                (
                    p.column.clone(),
                    p.target.clone(),
                    p.model.clone(),
                    p.effort.clone(),
                )
            })
            .collect();
        p.sort();
        p
    };
    a.profile == b.profile && a.strategy == b.strategy && pins(a) == pins(b)
}

/// Whether `target`'s `column` is the one it runs in now; `None` when the daemon does
/// not say.
fn in_use(s: &SettingsWire, i: usize, column: &str) -> Option<bool> {
    let active = s.active.get(i).filter(|a| !a.is_empty())?;
    Some(active == column)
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
            picking: None,
        });
        vec![Cmd::GetSettings]
    }

    /// The daemon's matrix: shown in the open picker.
    pub(crate) fn got_settings(&mut self, s: SettingsWire) -> Vec<Cmd> {
        match self.modal.as_mut() {
            Some(Modal::Model {
                settings, column, ..
            }) => match settings {
                // The answer to an earlier change: the one to the last is on its way.
                Some(now) if !same_choices(now, &s) => {}
                Some(now) => **now = s,
                None => {
                    // The cursor starts where a change takes effect.
                    *column = (0..COLUMNS.len())
                        .find(|c| in_use(&s, 0, COLUMNS[*c]) == Some(true))
                        .unwrap_or(0);
                    *settings = Some(Box::new(s));
                }
            },
            Some(Modal::Quick { settings, .. }) => *settings = Some(Box::new(s)),
            Some(
                Modal::Approvals { .. }
                | Modal::Resume { .. }
                | Modal::Projects { .. }
                | Modal::Settings { .. }
                | Modal::Memory { .. }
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
                picking: None,
            });
            return Vec::new();
        };
        let rows = HEAD_ROWS + s.targets.len();
        let mut cmds = Vec::new();
        let mut picking = None;
        match k.code {
            KeyCode::Up => row = row.saturating_sub(1),
            KeyCode::Down => row = (row + 1).min(rows.saturating_sub(1)),
            KeyCode::Left if row >= HEAD_ROWS => column = column.saturating_sub(1),
            KeyCode::Right if row >= HEAD_ROWS => column = (column + 1).min(COLUMNS.len() - 1),
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter if row == 0 => {
                let forward = k.code != KeyCode::Left;
                s.profile = stepped(&PROFILES, s.profile.as_deref(), forward);
                let now = s.profile.as_deref().unwrap_or("auto");
                cmds = self.keep(&s, format!("profile {now}: saved"));
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') | KeyCode::Enter if row == 1 => {
                let forward = k.code != KeyCode::Left;
                s.strategy = stepped(&STRATEGIES, s.strategy.as_deref(), forward);
                let now = s.strategy.as_deref().unwrap_or("auto");
                cmds = self.keep(&s, format!("selection {now}: saved"));
            }
            KeyCode::Enter | KeyCode::Char('m') if row >= HEAD_ROWS => {
                let now = pinned(&s, (row, column));
                picking = Some(now.map_or(0, |m| {
                    let at = offered(&s, row).iter().position(|o| *o == m);
                    at.map_or(0, |i| i + 1)
                }));
            }
            KeyCode::Char('e') if row >= HEAD_ROWS => {
                let target = s.targets[row - HEAD_ROWS].clone();
                let pin = cell(&mut s, COLUMNS[column], &target);
                pin.effort = stepped(&EFFORTS, pin.effort.as_deref(), true);
                let now = pin.effort.as_deref().unwrap_or("auto");
                let what = format!("effort {now}");
                cmds = self.keep_cell(&mut s, (row, column), &what);
            }
            _ => {}
        }
        self.modal = Some(Modal::Model {
            settings: Some(s),
            row,
            column,
            picking,
        });
        cmds
    }

    /// The open list of models: ↑↓ move, enter takes the model for the cell.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn pick_key(
        &mut self,
        code: KeyCode,
        mut settings: Option<Box<SettingsWire>>,
        (row, column): (usize, usize),
        mut at: usize,
    ) -> Vec<Cmd> {
        let mut picking = true;
        let mut cmds = Vec::new();
        if let Some(s) = &mut settings {
            // `auto` is the first entry.
            let offered = offered(s, row);
            match code {
                KeyCode::Up => at = at.saturating_sub(1),
                KeyCode::Down => at = (at + 1).min(offered.len()),
                KeyCode::Enter => {
                    let model = at.checked_sub(1).and_then(|i| offered.get(i).cloned());
                    let target = s.targets[row - HEAD_ROWS].clone();
                    let what = format!("model {}", model.as_deref().unwrap_or("auto"));
                    cell(s, COLUMNS[column], &target).model = model;
                    cmds = self.keep_cell(s, (row, column), &what);
                    picking = false;
                }
                _ => {}
            }
        }
        self.modal = Some(Modal::Model {
            settings,
            row,
            column,
            picking: picking.then_some(at),
        });
        cmds
    }

    /// Every change applies at once and stays (D-130), as in `/quick`.
    fn keep(&mut self, s: &SettingsWire, said: String) -> Vec<Cmd> {
        self.notice = Some(said);
        vec![Cmd::SetSettings {
            settings: Box::new(s.clone()),
            persist: true,
        }]
    }

    /// [`Self::keep`] for a cell; says so when its row runs in another column now.
    fn keep_cell(
        &mut self,
        s: &mut SettingsWire,
        (row, column): (usize, usize),
        what: &str,
    ) -> Vec<Cmd> {
        edited(s, (row, column));
        s.pins.retain(|p| p.model.is_some() || p.effort.is_some());
        let i = row - HEAD_ROWS;
        let (target, here) = (&s.targets[i], COLUMNS[column]);
        let what = openchef_core::text::sanitize(what);
        let said = if in_use(s, i, here) == Some(false) {
            format!(
                "{target}: {what} saved for {here}, but {target} runs in {} now (●)",
                s.active[i]
            )
        } else {
            format!("{target}: {what} saved")
        };
        self.keep(s, said)
    }

    /// A click on entry `i` of the open list takes it.
    pub(crate) fn take_model(&mut self, i: usize) -> Vec<Cmd> {
        if let Some(Modal::Model { picking, .. }) = self.modal.as_mut() {
            *picking = Some(i);
        }
        self.key(KeyEvent::from(KeyCode::Enter))
    }

    /// Whether `/model` is open on a list its CLI is still being asked for.
    pub(crate) fn lists_are_read(&self) -> bool {
        matches!(&self.modal, Some(Modal::Model { settings: Some(s), .. })
            if s.listed.iter().any(|l| l.problem.as_deref() == Some(LIST_READING)))
    }

    /// The lists read meanwhile join the open `/model`; its unsaved edits stay.
    pub(crate) fn got_listed(&mut self, listed: Vec<ListingWire>) -> Vec<Cmd> {
        if let Some(Modal::Model {
            settings: Some(s), ..
        }) = &mut self.modal
        {
            s.listed = listed;
        }
        Vec::new()
    }
}

/// The models a row can take: the configured agents', then those its CLI lists.
fn offered(s: &SettingsWire, row: usize) -> Vec<String> {
    let i = row.saturating_sub(HEAD_ROWS);
    let mut all = s.models.get(i).cloned().unwrap_or_default();
    for m in s.listed.get(i).map_or(&[][..], |l| &l.models) {
        if !all.contains(m) {
            all.push(m.clone());
        }
    }
    all
}

/// The model the user pinned in a cell.
fn pinned(s: &SettingsWire, (row, column): (usize, usize)) -> Option<String> {
    let target = s.targets.get(row.checked_sub(HEAD_ROWS)?)?;
    s.pins
        .iter()
        .find(|p| p.column == COLUMNS[column] && p.target == *target)
        .and_then(|p| p.model.clone())
}

/// Drops the daemon's preview of a cell: it was for the old pin, the next answer brings
/// the new one.
fn edited(s: &mut SettingsWire, (row, column): (usize, usize)) {
    let target = &s.targets[row - HEAD_ROWS];
    s.preview
        .retain(|p| !(p.column == COLUMNS[column] && p.target == *target));
}

/// The first of `len` entries shown when `room` of them fit around the highlighted one.
pub(crate) fn first_shown(at: usize, len: usize, room: usize) -> usize {
    at.saturating_sub(room / 2).min(len.saturating_sub(room))
}

/// Lines of [`list`] above and below the models.
const LIST_HEAD: usize = 2;
const LIST_FOOT: usize = 2;

/// The entry on line `line` of a [`list`] of `lines` lines, for a click.
#[must_use]
pub fn entry_at(
    s: &SettingsWire,
    row: usize,
    at: usize,
    line: usize,
    lines: usize,
) -> Option<usize> {
    let room = lines.checked_sub(LIST_HEAD + LIST_FOOT)?;
    let n = line.checked_sub(LIST_HEAD).filter(|n| *n < room)?;
    Some(first_shown(at, offered(s, row).len() + 1, room) + n)
}

/// Rows of the list's box that are not models: borders, title, note and keys.
const LIST_FRAME: usize = 8;

/// The models to choose from for a cell, as many as fit in `height` rows around the
/// highlighted one.
#[must_use]
pub fn list(
    s: &SettingsWire,
    (row, column): (usize, usize),
    at: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let i = row.saturating_sub(HEAD_ROWS);
    let target = s.targets.get(i).map_or("", String::as_str);
    let now = pinned(s, (row, column));
    let mut entries = vec![("auto — OpenChef chooses".to_owned(), now.is_none())];
    entries.extend(offered(s, row).into_iter().map(|m| {
        let current = now.as_ref() == Some(&m);
        (openchef_core::text::sanitize(&m), current)
    }));
    let room = height.saturating_sub(LIST_FRAME).clamp(1, entries.len());
    let first = first_shown(at, entries.len(), room);
    let mut out = vec![
        Line::from(vec![
            Span::raw(format!("   Model for {target} · ")),
            Span::styled(COLUMNS[column], accent().add_modifier(Modifier::BOLD)),
        ]),
        Line::raw(""),
    ];
    for (n, (name, current)) in entries.iter().enumerate().skip(first).take(room) {
        let mark = if *current { "  ● now" } else { "" };
        let mut spans = label(name, n == at);
        spans.push(Span::styled(mark, dim()));
        out.push(Line::from(spans));
    }
    let shown = if room < entries.len() {
        format!("   {}–{} of {}", first + 1, first + room, entries.len())
    } else {
        String::new()
    };
    let problem = s.listed.get(i).and_then(|l| l.problem.as_deref());
    out.push(Line::styled(
        problem.map_or(shown, |p| {
            format!("   {}", openchef_core::text::sanitize(p))
        }),
        dim(),
    ));
    out.push(Line::styled(
        "   ↑↓ choose · enter use it · esc back",
        dim(),
    ));
    out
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
    // A long name is cut: the line under the matrix has it whole.
    let text = if p.value.chars().count() > width {
        let cut: String = p.value.chars().take(width.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        format!("{:<width$}", p.value)
    };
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

/// The line under the matrix: the selected cell's model when the matrix had to cut it,
/// else what a `⊘` means. It takes the blank line, so the box stays as tall at 24 rows
/// (#502).
fn remark(s: &SettingsWire, row: usize, column: usize) -> Line<'static> {
    let cut = row
        .checked_sub(HEAD_ROWS)
        .and_then(|i| s.targets.get(i))
        .map(|t| shown(s, COLUMNS[column], t).0.value)
        .filter(|m| m.chars().count() > MODEL_W);
    if let Some(m) = cut {
        return Line::raw(format!("   {} = {m}", COLUMNS[column]));
    }
    let blocked = s
        .targets
        .iter()
        .any(|t| COLUMNS.iter().any(|c| shown(s, c, t).1.value == BLOCKED));
    if !blocked {
        return Line::raw("");
    }
    Line::from(vec![
        Span::styled(format!("   {BLOCKED}"), Style::new().fg(Color::Red)),
        Span::raw(" = no agent here runs this model: nothing can start on it"),
    ])
}

/// The picker: the profile and selection as choices, then one row per Chef and runtime
/// with model and effort under each profile. `auto` values are dim (what OpenChef would
/// pick now), pins bright; the selected cell is reversed. A narrow box leaves out the
/// profiles left of the selected one.
#[must_use]
pub fn lines(
    s: Option<&SettingsWire>,
    (row, column): (usize, usize),
    (width, height): (usize, usize),
) -> Vec<Line<'static>> {
    let Some(s) = s else {
        return vec![Line::styled(" reading the matrix…", dim())];
    };
    let profile = s.profile.as_deref().unwrap_or("auto");
    let strategy = s.strategy.as_deref().unwrap_or("auto");
    let mut out = vec![
        Line::raw(""),
        choices(
            "profile",
            &PROFILES,
            profile,
            row == 0,
            if profile == "auto" {
                // Short enough for 80 columns (#502).
                "by plan"
            } else {
                ""
            },
        ),
        choices("selection", &STRATEGIES, strategy, row == 1, ""),
        Line::raw(""),
    ];
    // The last cell needs no room for the mark of the next.
    let fit = (width.saturating_sub(LABEL + 1) / COLUMN_W).max(1);
    let first = (column + 1).saturating_sub(fit);
    let pad = " ".repeat(LABEL + 3);
    let mut heads = vec![Span::raw(pad.clone())];
    let mut subs = vec![Span::raw(pad)];
    for (c, col) in COLUMNS.iter().enumerate().skip(first) {
        let style = if row >= HEAD_ROWS && c == column {
            accent().add_modifier(Modifier::BOLD)
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };
        heads.push(Span::styled(format!("{col:<COLUMN_W$}"), style));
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
                format!(
                    "   {}",
                    "┄".repeat(LABEL + COLUMN_W * (COLUMNS.len() - first))
                ),
                dim(),
            ));
        }
        let mut spans = label(target, r == row);
        // The mark takes the last two columns before a cell, blank otherwise.
        let mark = |c: usize| match COLUMNS.get(c).and_then(|col| in_use(s, i, col)) {
            Some(true) => Span::styled(IN_USE, accent()),
            Some(false) | None => Span::raw("  "),
        };
        if let Some(name) = spans.last_mut() {
            let cut: String = name.content.chars().take(LABEL - 2).collect();
            name.content = cut.into();
        }
        spans.push(mark(first));
        for (c, col) in COLUMNS.iter().enumerate().skip(first) {
            let (model, effort) = shown(s, col, target);
            let here = r == row && c == column;
            spans.push(part(&model, MODEL_W, here));
            spans.push(Span::raw(" "));
            spans.push(part(&effort, EFFORT_W, here));
            spans.push(mark(c + 1));
        }
        out.push(Line::from(spans));
    }
    out.push(remark(s, row, column));
    out.push(Line::from(vec![
        Span::raw("   "),
        Span::styled("●", accent()),
        Span::raw(" = in use now   "),
        Span::styled("dim", dim()),
        Span::raw(" = auto, OpenChef chooses   "),
        Span::styled("bright", accent().add_modifier(Modifier::BOLD)),
        Span::raw(" = your pin"),
    ]));
    out.push(Line::styled(
        "   ↑↓ row · ←→ column · enter model · e effort · esc close · saves at once",
        dim(),
    ));
    // With every CLI set up the box is taller than 24 rows leave: the keys stay in view.
    if out.len() + 2 > height {
        out.retain(|l| l.width() > 0);
    }
    // Still too tall: on a cell, the profiles' names matter more than the choices above
    // them and the legend. ↑ brings the choices back.
    if out.len() + 2 > height && row >= HEAD_ROWS {
        out.remove(out.len() - 2);
        out.drain(..HEAD_ROWS);
    }
    out
}
