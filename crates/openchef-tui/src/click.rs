//! The mouse (after the demo, 2026-12-18): what is drawn can be clicked, so nothing
//! needs a key to be remembered. Each frame records where its targets are; a click
//! does what the key behind it does. Every key keeps working.

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Focus};

/// The top bar's sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// The conversation with Chef.
    Chat,
    /// Every running agent at once.
    Agents,
    /// The tasks.
    Work,
}

/// What a click on a drawn region does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Opens a section.
    Section(Section),
    /// Starts a new conversation (`/new`).
    NewChat,
    /// The folder's earlier conversations (`/resume`).
    Chats,
    /// The top bar's project menu.
    Projects,
    /// The next permission mode (`shift+tab`).
    Permissions,
    /// Isolated or team for new pipelines (`ctrl+t`).
    Mode,
    /// Where new tasks run (`/sandbox`).
    Sandbox,
    /// Away on or off (`/away`).
    Away,
    /// Opens the task at this index of the list.
    Task(usize),
    /// The CLIs screen, with each pool's quota.
    Clis,
    /// Checks every CLI again.
    CheckClis,
    /// Turns the CLI in this row on or off (D-131).
    CliSwitch(usize),
    /// Closes the CLIs screen.
    CloseClis,
    /// Opens or closes a CLI's details.
    Cli(usize),
    /// A running agent: selects it on the board, and a second click opens it whole.
    Agent(usize),
    /// A numbered choice of a box: the same as pressing its number.
    Key(char),
    /// From one agent back to all of them.
    Unzoom,
    /// Puts the home screen's example at this index in the input, to change or send.
    Example(usize),
    /// Opens the home screen's earlier conversation at this index.
    Earlier(usize),
    /// Sends what is typed (`enter`).
    Send,
    /// Steps a row of the settings panel back or (`true`) forward.
    Step(usize, bool),
    /// An entry of `/model`'s open list: takes it.
    Model(usize),
    /// The waiting request with this id.
    Request(i64),
    /// Every task's notable events (`ctrl+e`).
    Events,
    /// Asks whether to stop the shown agent's task.
    Stop,
    /// Stops it (`/cancel`).
    StopNow,
    /// Copies this Chef message of the conversation to the clipboard.
    Copy(usize),
    /// Sends this answer of the ones Chef offered under its last message.
    Answer(usize),
    /// Shows what a task changed: this message's task at the second index (#601).
    Changes(usize, usize),
    /// Opens the page of that task's project in the browser (#603).
    OpenPage(usize, usize),
    /// Asks Chef to take that task's change back.
    TakeBack(usize, usize),
    /// Starts the daemon that is not running (`/start`, #606).
    StartDaemon,
    /// Keeps it going.
    KeepGoing,
}

/// What the first click on Away says; the second one turns it on.
const AWAY_ASK: &str = "Away: Chef answers routine requests for you and new tasks run in the \
                        sandbox. Click again to turn it on.";

/// The targets of the last frame, in drawing order: a later one lies on top.
pub type Hits = std::cell::RefCell<Vec<(Rect, Target)>>;

/// A piece of a clickable line: what it shows and what a click on it does.
pub(crate) type Item = (Span<'static>, Option<Target>);

/// `items` in rows of at most `width` columns: one that does not fit starts the next row,
/// so a button is never cut (#589).
pub(crate) fn rows(items: Vec<Item>, width: u16) -> Vec<Vec<Item>> {
    let width = usize::from(width);
    let mut rows = vec![Vec::new()];
    let mut used = 0;
    for (span, target) in items {
        let wide = span.width();
        if used > 0 && used + wide > width {
            // A gap between two items is not needed where the row ends.
            if target.is_none() && span.content.trim().is_empty() {
                continue;
            }
            rows.push(vec![(Span::raw(" "), None)]);
            used = 1;
        }
        used += wide;
        if let Some(row) = rows.last_mut() {
            row.push((span, target));
        }
    }
    rows
}

/// `items` on one line in `area`, each target recorded where its text lands.
pub(crate) fn line(items: Vec<Item>, area: Rect, hits: &Hits) -> Line<'static> {
    let mut x = area.x;
    let mut spans = Vec::with_capacity(items.len());
    for (span, target) in items {
        let width = u16::try_from(span.width()).unwrap_or(u16::MAX);
        let shown = width.min(area.right().saturating_sub(x));
        if let Some(t) = target
            && shown > 0
        {
            hits.borrow_mut().push((Rect::new(x, area.y, shown, 1), t));
        }
        x = x.saturating_add(width);
        spans.push(span);
    }
    Line::from(spans)
}

impl App {
    /// The section on screen.
    #[must_use]
    pub fn section(&self) -> Section {
        if self.board {
            Section::Agents
        } else if self.work || self.focus == Focus::List {
            Section::Work
        } else {
            Section::Chat
        }
    }

    /// A left click at `column`, `row`: the target drawn there, the topmost first.
    pub(crate) fn click(&mut self, column: u16, row: u16) -> Vec<Cmd> {
        let target = self
            .hits
            .borrow()
            .iter()
            .rev()
            .find(|(r, _)| r.contains(ratatui::layout::Position::new(column, row)))
            .map(|(_, t)| *t);
        // A box answers only through its choices; what lies behind it waits.
        if self.modal.is_some() {
            return match target {
                Some(t @ (Target::Key(_) | Target::Step(..) | Target::Model(_))) => self.act_on(t),
                Some(_) | None => Vec::new(),
            };
        }
        // A popup closes on any key, and on a click.
        if self.popup.is_some() {
            self.popup = None;
            return Vec::new();
        }
        match target {
            Some(t) => self.act_on(t),
            None => Vec::new(),
        }
    }

    /// Task `t` of the conversation's message `m`.
    fn task_of(&self, m: usize, t: usize) -> Option<String> {
        self.chat.messages.get(m)?.tasks.get(t).cloned()
    }

    fn act_on(&mut self, target: Target) -> Vec<Cmd> {
        match target {
            Target::Section(s) => self.go(s),
            Target::NewChat => {
                self.go(Section::Chat);
                return self.new_conversation();
            }
            Target::Chats => return self.open_resume(),
            Target::Projects => return self.open_projects(),
            // `▾` promises a choice: the panel opens on the row, to choose from.
            Target::Permissions => return self.open_menu(crate::quick::Row::Permissions),
            Target::Mode => return self.open_menu(crate::quick::Row::Mode),
            Target::Sandbox => return self.open_sandbox(),
            Target::Task(i) if i < self.tasks.len() => {
                self.selected = i;
                return self.open();
            }
            Target::Task(_) => {}
            Target::Clis | Target::CheckClis => return self.open_clis(),
            Target::CloseClis => self.clis_open = false,
            Target::Cli(i) => self.toggle_cli(i),
            Target::CliSwitch(i) => return self.switch_cli(i),
            Target::Agent(i) => {
                if self.board && self.cell == i {
                    self.zoom = true;
                }
                self.cell = i;
                self.board = true;
                self.focus = Focus::Agents;
            }
            Target::Unzoom => {
                self.zoom = false;
                self.stop_asked = false;
            }
            Target::Example(i) => {
                if let Some(text) = crate::view::EXAMPLES.get(i) {
                    self.input.set(text);
                    self.focus = Focus::Input;
                }
            }
            Target::Earlier(i) => {
                if let Some(id) = self.earlier.get(i).map(|c| c.id) {
                    return self.switch_to(id);
                }
            }
            Target::Send => return self.submit(),
            Target::StartDaemon => return self.start_daemon(),
            Target::Step(i, forward) => return self.step_row(i, forward),
            Target::Model(i) => return self.take_model(i),
            Target::Stop => self.stop_asked = true,
            Target::StopNow => {
                self.stop_asked = false;
                return self.command(crate::input::Command::Cancel);
            }
            Target::KeepGoing => self.stop_asked = false,
            Target::Request(id) => self.open_request(id),
            Target::Events => return self.show_happenings(),
            Target::Answer(i) => {
                let Some(answer) = self
                    .chat
                    .messages
                    .last()
                    .and_then(|m| m.answers.get(i))
                    .cloned()
                else {
                    return Vec::new();
                };
                return self.say(answer);
            }
            Target::Changes(m, t) => {
                return self.task_of(m, t).map(Cmd::Diff).into_iter().collect();
            }
            Target::OpenPage(m, t) => {
                let page = self
                    .task_of(m, t)
                    .and_then(|id| self.tasks.iter().find(|t| t.id == id))
                    .and_then(|t| crate::page::of(&t.repo));
                return page.map(Cmd::OpenPage).into_iter().collect();
            }
            Target::TakeBack(m, t) => {
                let Some(id) = self.task_of(m, t) else {
                    return Vec::new();
                };
                return self.say(format!("Take back task {id}"));
            }
            Target::Copy(i) => {
                let Some(m) = self.chat.messages.get(i) else {
                    return Vec::new();
                };
                return vec![Cmd::Copy(m.text.clone())];
            }
            Target::Key(c) => {
                return self.key(crossterm::event::KeyEvent::new(
                    crossterm::event::KeyCode::Char(c),
                    crossterm::event::KeyModifiers::NONE,
                ));
            }
            Target::Away => return self.click_away(),
        }
        Vec::new()
    }

    /// `‹` and `›` on a row of the settings panel.
    fn step_row(&mut self, i: usize, forward: bool) -> Vec<Cmd> {
        if let Some(crate::app::Modal::Quick { row, .. }) = self.modal.as_mut() {
            *row = i;
        }
        let code = if forward {
            crossterm::event::KeyCode::Right
        } else {
            crossterm::event::KeyCode::Left
        };
        self.key(crossterm::event::KeyEvent::new(
            code,
            crossterm::event::KeyModifiers::NONE,
        ))
    }

    /// Away on or off; on only with a second click.
    fn click_away(&mut self) -> Vec<Cmd> {
        let on = !self.away.is_some_and(|w| w.on);
        // One stray click must not change who answers (#607).
        if on && self.notice.as_deref() != Some(AWAY_ASK) {
            self.notice = Some(AWAY_ASK.to_owned());
            return Vec::new();
        }
        vec![Cmd::SetAway(openchef_api::AwayWire { on, sandbox: on })]
    }

    /// Opens `section`; Agents only while one runs.
    pub(crate) fn go(&mut self, section: Section) {
        self.clis_open = false;
        self.stop_asked = false;
        self.work = section == Section::Work;
        match section {
            Section::Chat => {
                self.board = false;
                self.focus = Focus::Input;
            }
            Section::Agents if self.agents().is_empty() => {
                self.notice =
                    Some("no agent is working; they show here when a task runs".to_owned());
            }
            Section::Agents => {
                self.board = true;
                self.focus = Focus::Agents;
            }
            Section::Work => {
                self.board = false;
                self.focus = Focus::List;
            }
        }
    }
}
