//! The TUI's state and how it changes (D-043): `update` turns a message into new state
//! and the daemon calls to make. No I/O happens here.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use openchef_api::{DecideParams, PlanResult, QuotaResult, RunParams, TaskDetail, TaskWire};
use openchef_core::Approval;
use openchef_engine::{Event, EventKind};

use crate::input;
use crate::transcript::Transcript;

/// The most tasks the list asks the daemon for.
pub const LIST_LIMIT: u32 = 50;

/// Something that happened: a key, a tick, or the daemon's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Msg {
    /// A key was pressed.
    Key(KeyEvent),
    /// The terminal has this many rows now.
    Resize(u16),
    /// One second passed.
    Tick,
    /// The connection to the daemon is up.
    Connected,
    /// The connection is down; why.
    Disconnected(String),
    /// The task list.
    Tasks(Vec<TaskWire>),
    /// One task's detail, for the header.
    Detail(Box<TaskDetail>),
    /// A watch began: the task's past events.
    Watched {
        /// The task.
        id: String,
        /// Its past events, oldest first.
        events: Vec<Event>,
        /// Early events the daemon left out.
        omitted: usize,
    },
    /// A live event of a watched task.
    Event(Box<Event>),
    /// The daemon ended a watch.
    WatchEnded {
        /// The task.
        id: String,
        /// Why.
        reason: String,
    },
    /// A daemon call failed; the message is for the user.
    Failed(String),
    /// A task was started from the input line.
    Started(Box<TaskWire>),
    /// A task action finished; what to tell the user.
    Acted(String),
    /// The pools' quota, for `/quota`.
    Quota(Box<QuotaResult>),
    /// The requests waiting for the user (pending only).
    Approvals(Vec<Approval>),
    /// A request was settled.
    Decided(Box<Approval>),
    /// A pipeline's plan (read, or stored after an edit).
    Plan(Box<PlanResult>),
    /// The plan text the user edited, or why editing failed.
    Edited {
        /// The task.
        id: String,
        /// The edited JSON, or the error.
        result: Result<String, String>,
    },
}

/// A daemon call to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// List the tasks.
    RefreshTasks,
    /// Read one task's detail.
    Get(String),
    /// Watch a task, replaying its past events.
    Watch(String),
    /// Stop watching a task.
    Unwatch(String),
    /// Start a pipeline (`pipeline`) or a single-step run.
    Start {
        /// A pipeline rather than a run.
        pipeline: bool,
        /// The request.
        params: RunParams,
    },
    /// Cancel a task.
    Cancel(String),
    /// Retry a task.
    Retry(String),
    /// Merge a done task into the user's branch.
    Merge(String),
    /// Read the pools' quota.
    Quota,
    /// List the pending requests.
    RefreshApprovals,
    /// Settle a request.
    Decide(DecideParams),
    /// Read a pipeline's plan.
    GetPlan(String),
    /// Approve a plan.
    ApprovePlan(String),
    /// Reject a plan (cancels the task).
    RejectPlan(String),
    /// Let the user edit the plan text in `$EDITOR` (handled by the session, which
    /// gives the terminal to the editor).
    EditPlan {
        /// The task.
        id: String,
        /// The plan as pretty JSON.
        text: String,
    },
    /// Store an edited plan.
    SavePlan(Box<openchef_api::EditParams>),
}

/// Which pane keys go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The task list.
    List,
    /// The opened task.
    Task,
    /// The input line.
    Input,
}

/// Options for the tasks the input line starts (`/agent`, `/mode`, …); `None` leaves
/// the daemon's default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// A pinned agent.
    pub agent: Option<String>,
    /// `isolated` or `team`.
    pub mode: Option<String>,
    /// The importance floor.
    pub importance: Option<String>,
    /// The permission mode.
    pub permissions: Option<String>,
}

/// A focused box that acts: the waiting requests, or a plan awaiting approval (§12.2:
/// nothing is approved without it).
#[derive(Debug, Clone, PartialEq)]
pub enum Modal {
    /// The requests waiting for the user; `index` is the one shown.
    Approvals {
        /// The request shown.
        index: usize,
        /// A question's typed answer.
        answer: input::Line,
    },
    /// A pipeline's plan.
    Plan {
        /// The task.
        id: String,
        /// The plan, once read.
        plan: Option<Box<PlanResult>>,
        /// Lines scrolled down.
        scroll: usize,
    },
}

/// A box over the panes (`/help`, `/quota`); any key closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    /// Its title.
    pub title: String,
    /// Its lines.
    pub lines: Vec<String>,
}

/// The state of the daemon connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Dialling.
    Connecting,
    /// Connected.
    Up,
    /// Lost; why. The runtime keeps redialling.
    Down(String),
}

/// The task shown in the task pane.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    /// Its id.
    pub id: String,
    /// Its detail, once read.
    pub detail: Option<TaskDetail>,
    /// Its events as lines.
    pub transcript: Transcript,
    /// Lines scrolled back from the end; 0 follows new events.
    pub back: usize,
    /// The debate view instead of the events (`d`).
    pub debate: bool,
}

/// The whole TUI state.
#[derive(Debug, Clone, PartialEq)]
pub struct App {
    /// The tasks, unfinished first, newest first.
    pub tasks: Vec<TaskWire>,
    /// The selected row of the list.
    pub selected: usize,
    /// Where keys go.
    pub focus: Focus,
    /// The task in the task pane.
    pub opened: Option<Opened>,
    /// The daemon connection.
    pub link: Link,
    /// The last thing to tell the user (a failed call, a watch that ended).
    pub notice: Option<String>,
    /// Rows of the terminal, for paging.
    pub rows: u16,
    /// Leave the TUI.
    pub quit: bool,
    /// The input line.
    pub input: input::Line,
    /// Where keys go after the input line.
    pub back_to: Focus,
    /// Options of new tasks.
    pub options: Options,
    /// The directory new tasks run on (the TUI's working directory).
    pub cwd: String,
    /// A box over the panes.
    pub popup: Option<Popup>,
    /// The requests waiting for the user.
    pub approvals: Vec<Approval>,
    /// The focused box, if open.
    pub modal: Option<Modal>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            selected: 0,
            focus: Focus::List,
            opened: None,
            link: Link::Connecting,
            notice: None,
            rows: 24,
            quit: false,
            input: input::Line::default(),
            back_to: Focus::List,
            options: Options::default(),
            cwd: String::new(),
            popup: None,
            approvals: Vec::new(),
            modal: None,
        }
    }
}

/// Whether a task status is final (`done`, `failed`, `cancelled`).
fn terminal(status: &str) -> bool {
    matches!(status, "done" | "failed" | "cancelled")
}

impl App {
    /// The selected task, if any.
    #[must_use]
    pub fn selected_task(&self) -> Option<&TaskWire> {
        self.tasks.get(self.selected)
    }

    /// Lines one page scrolls: the rows of the event stream, at least one.
    fn page(&self) -> usize {
        usize::from(self.rows.saturating_sub(8)).max(1)
    }

    /// Applies `msg` and returns the daemon calls it needs.
    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        match msg {
            Msg::Key(k) => self.key(k),
            Msg::Resize(rows) => {
                self.rows = rows;
                Vec::new()
            }
            Msg::Tick => self.refresh(),
            Msg::Connected => {
                self.link = Link::Up;
                self.notice = None;
                let mut cmds = vec![Cmd::RefreshTasks, Cmd::RefreshApprovals];
                if let Some(o) = &self.opened {
                    // A new connection has no watches: watch again from the start.
                    cmds.push(Cmd::Watch(o.id.clone()));
                    cmds.push(Cmd::Get(o.id.clone()));
                }
                cmds
            }
            Msg::Disconnected(why) => {
                self.link = Link::Down(why);
                Vec::new()
            }
            Msg::Tasks(tasks) => {
                self.set_tasks(tasks);
                Vec::new()
            }
            Msg::Detail(d) => {
                if let Some(o) = self.opened.as_mut().filter(|o| o.id == d.task.id) {
                    o.detail = Some(*d);
                }
                Vec::new()
            }
            Msg::Watched {
                id,
                events,
                omitted,
            } => {
                if let Some(o) = self.opened.as_mut().filter(|o| o.id == id) {
                    o.transcript = Transcript::default();
                    if omitted > 0 {
                        o.transcript
                            .note(&format!("{omitted} earlier events not shown"));
                    }
                    for ev in &events {
                        o.transcript.push(ev);
                    }
                    o.back = 0;
                }
                Vec::new()
            }
            Msg::Event(ev) => self.event(&ev),
            Msg::WatchEnded { id, reason } => {
                if self.opened.as_ref().is_some_and(|o| o.id == id) {
                    self.notice = Some(format!("stopped following {id}: {reason}"));
                }
                Vec::new()
            }
            Msg::Failed(why) => {
                self.notice = Some(why);
                Vec::new()
            }
            Msg::Started(t) => {
                let mut cmds = self.open_id(&t.id);
                self.notice = Some(format!("started {} {}", t.kind, t.id));
                cmds.push(Cmd::RefreshTasks);
                cmds
            }
            Msg::Acted(text) => {
                self.notice = Some(text);
                self.refresh()
            }
            Msg::Quota(q) => {
                self.popup = Some(crate::prompting::quota_popup(&q));
                Vec::new()
            }
            Msg::Approvals(list) => {
                self.set_approvals(list);
                Vec::new()
            }
            Msg::Decided(a) => self.decided(&a),
            Msg::Plan(p) => {
                self.got_plan(p);
                Vec::new()
            }
            Msg::Edited { id, result } => self.edited(&id, result),
        }
    }

    /// The periodic refresh: the list, and the opened task's header.
    pub(crate) fn refresh(&self) -> Vec<Cmd> {
        if self.link != Link::Up {
            return Vec::new();
        }
        let mut cmds = vec![Cmd::RefreshTasks, Cmd::RefreshApprovals];
        if let Some(o) = &self.opened {
            cmds.push(Cmd::Get(o.id.clone()));
        }
        cmds
    }

    /// Sorts the list (unfinished first, newest first) and keeps the selected task.
    fn set_tasks(&mut self, mut tasks: Vec<TaskWire>) {
        let keep = self.selected_task().map(|t| t.id.clone());
        tasks.sort_by(|a, b| {
            terminal(&a.status)
                .cmp(&terminal(&b.status))
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        self.tasks = tasks;
        self.selected = keep
            .and_then(|id| self.tasks.iter().position(|t| t.id == id))
            .unwrap_or(0)
            .min(self.tasks.len().saturating_sub(1));
    }

    fn event(&mut self, ev: &Event) -> Vec<Cmd> {
        let Some(o) = self.opened.as_mut().filter(|o| o.id == ev.task.as_str()) else {
            return Vec::new();
        };
        let added = o.transcript.push(ev);
        if o.back > 0 {
            o.back += added; // keep what the user scrolled to in place
        }
        if ev.kind == EventKind::TaskStatus {
            return vec![Cmd::Get(o.id.clone()), Cmd::RefreshTasks];
        }
        Vec::new()
    }

    fn key(&mut self, k: KeyEvent) -> Vec<Cmd> {
        if k.kind == KeyEventKind::Release {
            return Vec::new();
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            // Leaving the TUI never stops work (§3).
            self.quit = true;
            return Vec::new();
        }
        if self.popup.take().is_some() {
            return Vec::new(); // any key closes the box
        }
        if self.modal.is_some() {
            return self.modal_key(k);
        }
        if self.focus != Focus::Input && k.code == KeyCode::Char('a') && !self.approvals.is_empty()
        {
            self.modal = Some(Modal::Approvals {
                index: 0,
                answer: input::Line::default(),
            });
            return Vec::new();
        }
        if self.focus != Focus::Input && k.code == KeyCode::Char('p') {
            return self.open_plan();
        }
        if self.focus != Focus::Input
            && matches!(k.code, KeyCode::Char('/' | 'i'))
            && !k.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.back_to = self.focus;
            self.focus = Focus::Input;
            if k.code == KeyCode::Char('/') {
                self.input.set("/");
            }
            return Vec::new();
        }
        match self.focus {
            Focus::List => self.list_key(k.code),
            Focus::Task => {
                self.task_key(k.code);
                Vec::new()
            }
            Focus::Input => self.input_key(k),
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn list_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < self.tasks.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => return self.open(),
            KeyCode::Tab if self.opened.is_some() => self.focus = Focus::Task,
            KeyCode::Char('r') => return self.refresh(),
            KeyCode::Char('q') => self.quit = true,
            _ => {}
        }
        Vec::new()
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn task_key(&mut self, code: KeyCode) {
        let page = self.page();
        let Some(o) = self.opened.as_mut() else {
            self.focus = Focus::List;
            return;
        };
        let max = if o.debate {
            o.detail
                .as_ref()
                .map_or(0, |d| crate::debate::lines(d).len())
        } else {
            o.transcript.len()
        };
        match code {
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') | KeyCode::Tab => {
                self.focus = Focus::List;
            }
            KeyCode::Up | KeyCode::Char('k') => o.back = (o.back + 1).min(max),
            KeyCode::Down | KeyCode::Char('j') => o.back = o.back.saturating_sub(1),
            KeyCode::PageUp => o.back = (o.back + page).min(max),
            KeyCode::PageDown => o.back = o.back.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => o.back = max,
            KeyCode::End | KeyCode::Char('G') => o.back = 0,
            KeyCode::Char('d') => {
                o.debate = !o.debate;
                // The debate reads from the top, the events from the newest.
                o.back = if o.debate {
                    o.detail
                        .as_ref()
                        .map_or(0, |d| crate::debate::lines(d).len())
                } else {
                    0
                };
            }
            _ => {}
        }
    }

    /// Opens the selected task: watch it (and stop watching the previous one).
    fn open(&mut self) -> Vec<Cmd> {
        let Some(id) = self.selected_task().map(|t| t.id.clone()) else {
            return Vec::new();
        };
        self.open_id(&id)
    }

    /// Opens task `id` in the task pane.
    pub(crate) fn open_id(&mut self, id: &str) -> Vec<Cmd> {
        let id = id.to_owned();
        if let Some(i) = self.tasks.iter().position(|t| t.id == id) {
            self.selected = i;
        }
        self.focus = Focus::Task;
        if self.opened.as_ref().is_some_and(|o| o.id == id) {
            return Vec::new();
        }
        let mut cmds = Vec::new();
        if let Some(old) = self.opened.take() {
            cmds.push(Cmd::Unwatch(old.id));
        }
        self.opened = Some(Opened {
            id: id.clone(),
            detail: None,
            transcript: Transcript::default(),
            back: 0,
            debate: false,
        });
        self.notice = None;
        cmds.push(Cmd::Watch(id.clone()));
        cmds.push(Cmd::Get(id));
        cmds
    }
}
