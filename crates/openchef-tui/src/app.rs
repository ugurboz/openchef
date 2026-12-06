//! The TUI's state and how it changes (D-043): `update` turns a message into new state
//! and the daemon calls to make. No I/O happens here.

use std::collections::{BTreeMap, BTreeSet};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use openchef_api::{
    DecideParams, PlanResult, QuotaResult, Report, RunParams, TaskDetail, TaskWire,
};
use openchef_config::Layout;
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
    /// Text was pasted (R6.6): it goes into the input as one line and never submits.
    Paste(String),
    /// The console asks the session to end (`ctrl+break`, its window closing): leave
    /// as `/quit` does, so the terminal is restored (R6.6).
    Leave,
    /// One second passed.
    Tick,
    /// The connection to the daemon is up.
    Connected,
    /// The connection is down; why.
    Disconnected(String),
    /// The task list.
    Tasks(Vec<TaskWire>),
    /// The custom status line's output, or why it failed.
    StatusLine(Result<Vec<String>, String>),
    /// What kind of folder `dir` is, for the empty screen (D-049).
    FolderKind {
        /// The folder asked about.
        dir: String,
        /// Its kind, for the user.
        kind: String,
    },
    /// The `/model` matrix.
    Settings(Box<openchef_api::SettingsWire>),
    /// What the user said, as the daemon recorded it, and its conversation.
    ChatSent(Box<openchef_api::ChatSent>),
    /// A conversation's history: a watch began.
    Chat(Box<openchef_api::ChatWire>),
    /// A message said in a watched conversation.
    ChatMessage(Box<openchef_api::MessageWire>),
    /// The folder's conversations, for `/resume` (`resume`) or `--continue`.
    Conversations {
        /// The last spoken in first.
        list: Vec<openchef_api::ConversationWire>,
        /// For the `/resume` picker; else the first is reopened.
        resume: bool,
    },
    /// The `/settings` values in `config.toml`.
    Config(Box<openchef_api::ConfigWire>),
    /// Whether this machine can sandbox, for `/sandbox`.
    SandboxCheck(Box<openchef_api::SandboxCheckWire>),
    /// The sandbox mode was saved: on or off (D-067).
    SandboxSet(bool),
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
    /// The projects a request named (D-053), best first; empty runs it where it is.
    Projects {
        /// The request.
        request: crate::input::Command,
        /// The projects' folders.
        dirs: Vec<String>,
    },
    /// A task was started from the input line.
    Started(Box<TaskWire>),
    /// A task action finished; what to tell the user.
    Acted(String),
    /// The pools' quota, for `/quota`.
    Quota(Box<QuotaResult>),
    /// Chef's state (D-046).
    Chef(Box<openchef_api::ChefWire>),
    /// The requests waiting for the user (pending only).
    Approvals(Vec<Approval>),
    /// A request was settled.
    Decided(Box<Approval>),
    /// A pipeline's plan (read, or stored after an edit).
    Plan(Box<PlanResult>),
    /// A task's report (§21.4).
    Report(Box<Report>),
    /// The plan text the user edited, or why editing failed.
    Edited {
        /// The task.
        id: String,
        /// The edited JSON, or the error.
        result: Result<String, String>,
    },
}

/// A request that named another folder: `enter` runs it there, `esc` here (D-049).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The folders the request named, best first.
    pub dirs: Vec<String>,
    /// The one `enter` moves to.
    pub at: usize,
    /// The request, as parsed.
    pub request: crate::input::Command,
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
    /// Read a task's report (§21.4).
    Report(String),
    /// Read the pools' quota.
    Quota,
    /// Read Chef's state.
    Chef,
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
    /// Read the `/model` matrix.
    GetSettings,
    /// Replace the `/model` matrix; `persist` also writes `config.toml`.
    SetSettings {
        /// The matrix.
        settings: Box<openchef_api::SettingsWire>,
        /// Write the config file too.
        persist: bool,
    },
    /// Say something to Chef; `conversation` `None` opens a new one.
    ChatSend {
        /// The folder the conversation belongs to.
        dir: String,
        /// The conversation to continue.
        conversation: Option<i64>,
        /// What the user said.
        text: String,
    },
    /// Follow a conversation: its history, then each new message.
    ChatWatch(i64),
    /// Stop following a conversation.
    ChatUnwatch(i64),
    /// The folder's conversations, for `/resume` (`resume`) or `--continue`.
    ChatList {
        /// The folder.
        dir: String,
        /// For the picker.
        resume: bool,
    },
    /// Read the `/settings` values from `config.toml`.
    GetConfig,
    /// Write the `/settings` values into `config.toml`.
    SetConfig(Box<openchef_api::ConfigWire>),
    /// Ask whether this machine can sandbox.
    SandboxCheck,
    /// Save the sandbox mode for new tasks (`[sandbox] default`, D-067).
    SetSandbox(bool),
    /// Run the custom status line command with this JSON on its stdin (handled by the
    /// session, not the daemon).
    StatusLine(String),
    /// Keep a submitted line in the history file (handled by the session).
    Remember(String),
    /// Look for the projects a request names before running it (D-053).
    FindProject {
        /// The request.
        request: crate::input::Command,
        /// Its text.
        text: String,
        /// The folder it would run in.
        cwd: String,
    },
    /// Find out what kind of folder this is (it runs git; handled by the session off
    /// the input loop, #105).
    FolderKind(String),
}

/// Which pane keys go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The running agents in the centre.
    Agents,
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
        /// A question's typed answer, or what a denied agent is told to do instead.
        answer: input::Line,
        /// The highlighted choice of a permission request (↑↓), as in Claude Code.
        choice: usize,
    },
    /// `/model`: the matrix, once read; the selected row and column.
    Model {
        /// The matrix.
        settings: Option<Box<openchef_api::SettingsWire>>,
        /// The row: profile, selection, then Chef and the runtimes.
        row: usize,
        /// The column of a matrix row.
        column: usize,
    },
    /// `/resume`: the folder's conversations and the selected one.
    Resume {
        /// The last spoken in first.
        list: Vec<openchef_api::ConversationWire>,
        /// The selected one.
        at: usize,
    },
    /// `/settings`: the values, once read; the selected row.
    Settings {
        /// The values in `config.toml`.
        values: Option<Box<openchef_api::ConfigWire>>,
        /// The selected row.
        row: usize,
    },
    /// `/sandbox`: the machine's check, once read, and the highlighted choice.
    Sandbox {
        /// Whether this machine can sandbox.
        check: Option<openchef_api::SandboxCheckWire>,
        /// 0 "Yes, switch", 1 "No, keep".
        choice: usize,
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

/// A box over the panes (`/help`, `/quota`); any key closes it, except the arrows
/// and page keys when it has more lines than the terminal shows: they scroll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Popup {
    /// Its title.
    pub title: String,
    /// Its lines.
    pub lines: Vec<String>,
    /// Lines scrolled down.
    pub scroll: usize,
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
    /// The debate view instead of the events (`ctrl+o`).
    pub debate: bool,
    /// The task's report, shown instead of the events once read (`/report`, §21.4).
    pub report: Option<Box<Report>>,
    /// Chef's decisions on the task instead of the events (`/decisions`, R7.C4).
    pub decisions: bool,
}

/// The whole TUI state.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent screen switches, not a state machine"
)]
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
    /// The selected row of the `/` popup.
    pub completion: usize,
    /// `esc` hid the `/` popup until the input changes.
    pub completion_hidden: bool,
    /// The first `ctrl+c` on an empty input, waiting for the second (D-047).
    pub quit_armed: Option<time::OffsetDateTime>,
    /// When a key was last typed into the input; boxes open only after a pause.
    pub last_typed: Option<time::OffsetDateTime>,
    /// When the open box appeared; its first keys are dropped.
    pub modal_opened: Option<time::OffsetDateTime>,
    /// Requests the user dismissed with `esc`; they do not reopen by themselves.
    pub dismissed: BTreeSet<i64>,
    /// Tasks whose plan box the user dismissed.
    pub dismissed_plans: BTreeSet<String>,
    /// What kind of folder requests run in (D-049), for the empty screen.
    pub cwd_kind: Option<String>,
    /// Where submitted lines are kept across sessions; `None` keeps them in memory.
    pub history_file: Option<std::path::PathBuf>,
    /// Options of new tasks.
    pub options: Options,
    /// The directory new tasks run on (the TUI's working directory, or `/cd`).
    pub cwd: String,
    /// A request waiting for the user to say where it runs (D-049).
    pub offer: Option<Offer>,
    /// A box over the panes.
    pub popup: Option<Popup>,
    /// The requests waiting for the user.
    pub approvals: Vec<Approval>,
    /// The focused box, if open.
    pub modal: Option<Modal>,
    /// How the centre arranges the agents (D-045).
    pub layout: Layout,
    /// The right column is shown (`ctrl+b`).
    pub side: bool,
    /// The detail of every unfinished task, for the agents and their places.
    pub details: BTreeMap<String, TaskDetail>,
    /// Each running attempt's events, by attempt id.
    pub streams: BTreeMap<i64, Transcript>,
    /// Tasks this connection watches.
    pub watching: BTreeSet<String>,
    /// The focused agent (index into [`App::agents`]).
    pub cell: usize,
    /// The focused agent fills the centre.
    pub zoom: bool,
    /// Sandbox mode: the tasks the TUI starts run in the sandbox (D-067).
    pub sandbox: bool,
    /// The agents' board (the grid, tabs or list) replaces the conversation: `enter`
    /// on the strip under it (R7.O4).
    pub board: bool,
    /// The conversation with Chef in the centre (R7.O4).
    pub chat: crate::chat::Chat,
    /// The time now, set by the runtime before each update; countdowns use it.
    pub now: Option<time::OffsetDateTime>,
    /// Ticks since start: the quota refresh period and the stage tree's pulse.
    pub ticks: u64,
    /// The pools' quota, for the right column.
    pub quota: Option<QuotaResult>,
    /// Chef's state, for the status line (D-046).
    pub chef: Option<openchef_api::ChefWire>,
    /// `/quota` asked for the popup with the next answer.
    pub quota_popup: bool,
    /// `/chef` waits for Chef's state to show it.
    pub chef_popup: bool,
    /// The permission mode new tasks get when none is chosen (settings `defaultMode`).
    pub default_permissions: String,
    /// The custom status line command (`[tui.statusline] command`).
    pub statusline: Option<String>,
    /// Its last output (at most two lines), or why it failed.
    pub status_extra: Vec<String>,
    /// The command is running; the next run waits for it.
    pub status_busy: bool,
    /// Draw without colours (`NO_COLOR`); states stay readable through their glyphs.
    pub no_color: bool,
    /// The glyphs the screen is drawn with (`[tui] glyphs`, R6.6).
    pub glyphs: crate::glyphs::Glyphs,
    /// Notable events of every followed task, newest last (`ctrl+e` lists them); the
    /// newest shows above the input.
    pub happenings: Vec<String>,
}

/// The most notable events kept for `ctrl+e`.
pub const HAPPENINGS: usize = 50;

/// Permission modes `shift+tab` cycles through, as Claude Code (§9.1); `dontAsk` and
/// `bypassPermissions` come only from flags or settings.
pub const PERMISSION_CYCLE: [&str; 4] = ["manual", "acceptEdits", "plan", "auto"];

/// Ticks between two quota refreshes.
pub const QUOTA_EVERY: u64 = 15;

/// Ticks between two quota refreshes while no pool has been observed yet.
pub const QUOTA_EVERY_EARLY: u64 = 3;

/// The second `ctrl+c` must come within this long of the first.
const QUIT_WINDOW: time::Duration = time::Duration::seconds(2);

/// A box opens by itself only after the input was left alone this long.
pub(crate) const IDLE_BEFORE_BOX: time::Duration = time::Duration::seconds(1);

/// Keys in a box's first moments are dropped: they were meant for the input.
const BOX_DEAF: time::Duration = time::Duration::milliseconds(500);

/// What `ctrl+c` on an empty input says first.
pub const QUIT_HINT: &str = "press ctrl+c again to exit (tasks keep running)";

impl Default for App {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            selected: 0,
            focus: Focus::Input,
            opened: None,
            link: Link::Connecting,
            notice: None,
            rows: 24,
            quit: false,
            input: input::Line::default(),
            completion: 0,
            completion_hidden: false,
            quit_armed: None,
            last_typed: None,
            modal_opened: None,
            dismissed: BTreeSet::new(),
            dismissed_plans: BTreeSet::new(),
            cwd_kind: None,
            history_file: None,
            options: Options::default(),
            cwd: String::new(),
            offer: None,
            popup: None,
            approvals: Vec::new(),
            modal: None,
            layout: Layout::Grid,
            side: true,
            details: BTreeMap::new(),
            streams: BTreeMap::new(),
            watching: BTreeSet::new(),
            cell: 0,
            zoom: false,
            sandbox: false,
            board: false,
            chat: crate::chat::Chat::default(),
            now: None,
            ticks: 0,
            quota: None,
            chef: None,
            quota_popup: false,
            chef_popup: false,
            default_permissions: "manual".to_owned(),
            statusline: None,
            status_extra: Vec::new(),
            status_busy: false,
            happenings: Vec::new(),
            no_color: false,
            glyphs: crate::glyphs::Glyphs::Unicode,
        }
    }
}

/// Whether a task status is final (`done`, `failed`, `cancelled`).
fn terminal(status: &str) -> bool {
    matches!(status, "done" | "failed" | "cancelled")
}

/// Whether a task has agents at work, so the centre follows it.
fn active(status: &str) -> bool {
    !openchef_api::finished(status)
}

impl App {
    /// The requests waiting for the user: those Chef decides first stay out of sight
    /// until Chef hands them over (D-046, D-057).
    pub fn waiting_for_user(&self) -> impl Iterator<Item = &openchef_core::Approval> {
        self.approvals.iter().filter(|a| !a.chef)
    }

    /// How many requests Chef is deciding now.
    #[must_use]
    pub fn chef_deciding(&self) -> usize {
        self.approvals.iter().filter(|a| a.chef).count()
    }

    /// The selected task, if any.
    #[must_use]
    pub fn selected_task(&self) -> Option<&TaskWire> {
        self.tasks.get(self.selected)
    }

    /// Lines one page scrolls: the rows of the event stream, at least one.
    fn page(&self) -> usize {
        usize::from(self.rows.saturating_sub(8)).max(1)
    }

    /// Lines a box over the panes shows at once: the panes' rows (the terminal without
    /// header, notice, input, key and status lines) inside its border; at least one.
    #[must_use]
    pub fn popup_page(&self) -> usize {
        let around = 7 + crate::footer::extra_lines(self).len() + 2;
        usize::from(self.rows).saturating_sub(around).max(1)
    }

    /// A key while a box is open: the arrows and page keys scroll one that does not fit;
    /// any other key, or any key on one that fits, closes it.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: every key without a scroll binding closes the box"
    )]
    fn popup_key(&mut self, code: KeyCode) {
        let page = self.popup_page();
        let Some(p) = self.popup.as_mut() else {
            return;
        };
        let last = p.lines.len().saturating_sub(page);
        let to = match code {
            _ if last == 0 => None,
            KeyCode::Up => Some(p.scroll.saturating_sub(1)),
            KeyCode::Down => Some(p.scroll.saturating_add(1)),
            KeyCode::PageUp => Some(p.scroll.saturating_sub(page)),
            KeyCode::PageDown => Some(p.scroll.saturating_add(page)),
            KeyCode::Home => Some(0),
            KeyCode::End => Some(last),
            _ => None,
        };
        match to {
            Some(to) => p.scroll = to.min(last),
            None => self.popup = None,
        }
    }

    /// A new connection: everything is read again; it has no watches, so the opened
    /// task's is re-established.
    fn connected(&mut self) -> Vec<Cmd> {
        self.link = Link::Up;
        self.notice = None;
        self.watching.clear();
        let mut cmds = vec![
            Cmd::RefreshTasks,
            Cmd::RefreshApprovals,
            Cmd::Quota,
            Cmd::Chef,
        ];
        if let Some(o) = &self.opened {
            self.watching.insert(o.id.clone());
            cmds.push(Cmd::Watch(o.id.clone()));
            cmds.push(Cmd::Get(o.id.clone()));
        }
        cmds.extend(self.chat_connected());
        cmds
    }

    /// A watch began: the task's past events replace its transcript.
    fn watched(&mut self, id: &str, events: &[Event], omitted: usize) -> Vec<Cmd> {
        self.replay_streams(events);
        if let Some(o) = self.opened.as_mut().filter(|o| o.id == id) {
            o.transcript = Transcript::default();
            if omitted > 0 {
                o.transcript
                    .note(&format!("{omitted} earlier events not shown"));
            }
            for ev in events {
                o.transcript.push(ev);
            }
            o.back = 0;
        }
        Vec::new()
    }

    /// Applies `msg` and returns the daemon calls it needs.
    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        match msg {
            Msg::Key(k) => self.key(k),
            Msg::Paste(text) => self.paste(&text),
            Msg::Leave => {
                self.quit = true;
                Vec::new()
            }
            Msg::Resize(rows) => {
                self.rows = rows;
                Vec::new()
            }
            Msg::Tick => self.tick(),
            Msg::Settings(s) => {
                self.got_settings(*s);
                Vec::new()
            }
            Msg::ChatSent(s) => self.chat_sent(*s),
            Msg::Chat(c) => self.chat_history(*c),
            Msg::ChatMessage(m) => self.chat_message(*m),
            Msg::Conversations { list, resume } => self.got_conversations(list, resume),
            Msg::Config(c) => self.got_config(*c),
            Msg::SandboxCheck(w) => self.got_sandbox_check(*w),
            Msg::SandboxSet(on) => self.sandbox_saved(on),
            Msg::StatusLine(out) => self.status_line_done(out),
            Msg::FolderKind { dir, kind } => {
                // An answer for a folder the user has left since is stale.
                if dir == self.cwd {
                    self.cwd_kind = Some(kind);
                }
                Vec::new()
            }
            Msg::Connected => self.connected(),
            Msg::Disconnected(why) => {
                self.link = Link::Down(why);
                Vec::new()
            }
            Msg::Tasks(tasks) => {
                self.set_tasks(tasks);
                let mut cmds = self.follow();
                cmds.extend(self.prompt_waiting());
                cmds
            }
            Msg::Detail(d) => self.got_detail(*d),
            Msg::Watched {
                id,
                events,
                omitted,
            } => self.watched(&id, &events, omitted),
            Msg::Event(ev) => self.event(&ev),
            Msg::WatchEnded { id, reason } => {
                self.watching.remove(&id);
                if self.opened.as_ref().is_some_and(|o| o.id == id) {
                    self.notice = Some(format!("stopped following {id}: {reason}"));
                }
                Vec::new()
            }
            Msg::Failed(why) => {
                self.notice = Some(why);
                Vec::new()
            }
            Msg::Projects { request, dirs } => self.projects_found(request, dirs),
            Msg::Started(t) => {
                let mut cmds = self.open_id(&t.id);
                self.focus = Focus::Input; // keep typing, as Claude Code
                self.notice = Some(format!("started {} {}", t.kind, t.id));
                cmds.push(Cmd::RefreshTasks);
                cmds
            }
            Msg::Acted(text) => {
                self.notice = Some(text);
                self.refresh()
            }
            Msg::Quota(q) => {
                if std::mem::take(&mut self.quota_popup) {
                    self.popup = Some(crate::prompting::quota_popup(&q));
                }
                self.quota = Some(*q);
                Vec::new()
            }
            Msg::Chef(c) => {
                if std::mem::take(&mut self.chef_popup) {
                    self.popup = Some(crate::prompting::chef_popup(&c));
                }
                self.chef = Some(*c);
                Vec::new()
            }
            Msg::Approvals(list) => {
                self.set_approvals(list);
                self.prompt_waiting()
            }
            Msg::Decided(a) => self.decided(&a),
            Msg::Plan(p) => {
                self.got_plan(p);
                Vec::new()
            }
            Msg::Report(r) => {
                self.got_report(r);
                Vec::new()
            }
            Msg::Edited { id, result } => self.edited(&id, result),
        }
    }

    /// The periodic refresh: the list, the requests, and the detail of every task the
    /// centre follows or the task pane shows.
    pub(crate) fn refresh(&self) -> Vec<Cmd> {
        if self.link != Link::Up {
            return Vec::new();
        }
        let mut cmds = vec![Cmd::RefreshTasks, Cmd::RefreshApprovals];
        let opened = self.opened.as_ref().map(|o| o.id.clone());
        for id in self.details.keys().chain(opened.iter()) {
            let get = Cmd::Get(id.clone());
            if !cmds.contains(&get) {
                cmds.push(get);
            }
        }
        cmds
    }

    /// Watches every unfinished task and stops watching the others (the opened task
    /// stays watched), so each running agent's events arrive.
    fn follow(&mut self) -> Vec<Cmd> {
        let want: BTreeSet<String> = self
            .tasks
            .iter()
            .filter(|t| active(&t.status))
            .map(|t| t.id.clone())
            .collect();
        let opened = self.opened.as_ref().map(|o| o.id.clone());
        let mut cmds = Vec::new();
        for id in &want {
            if self.watching.insert(id.clone()) {
                cmds.push(Cmd::Watch(id.clone()));
                cmds.push(Cmd::Get(id.clone()));
            }
        }
        let stale: Vec<String> = self
            .watching
            .iter()
            .filter(|id| !want.contains(*id) && opened.as_ref() != Some(*id))
            .cloned()
            .collect();
        for id in stale {
            self.watching.remove(&id);
            cmds.push(Cmd::Unwatch(id));
        }
        self.details.retain(|id, _| want.contains(id));
        self.prune_streams();
        cmds
    }

    /// Whether the centre follows task `id` (it is unfinished), so it stays watched.
    fn followed(&self, id: &str) -> bool {
        self.tasks.iter().any(|t| t.id == id && active(&t.status))
    }

    /// A task's detail: for the centre, the task pane, and a plan that may now wait.
    fn got_detail(&mut self, d: TaskDetail) -> Vec<Cmd> {
        self.set_detail(&d);
        if let Some(o) = self.opened.as_mut().filter(|o| o.id == d.task.id) {
            o.detail = Some(d);
        }
        self.prompt_waiting()
    }

    /// Keeps the detail of an unfinished task for the centre.
    fn set_detail(&mut self, d: &TaskDetail) {
        if active(&d.task.status) {
            self.details.insert(d.task.id.clone(), d.clone());
        } else {
            self.details.remove(&d.task.id);
        }
        self.prune_streams();
    }

    /// Drops the streams of attempts that no longer run.
    fn prune_streams(&mut self) {
        let live: BTreeSet<i64> = self
            .details
            .values()
            .flat_map(|d| d.attempts.iter())
            .filter(|a| crate::agents::running(a))
            .map(|a| a.id)
            .collect();
        self.streams.retain(|id, _| live.contains(id));
    }

    /// A watch's replay rebuilds the streams of the attempts it mentions.
    fn replay_streams(&mut self, events: &[Event]) {
        let mut seen = BTreeSet::new();
        for ev in events {
            if let Some(attempt) = ev.attempt {
                if seen.insert(attempt) {
                    self.streams.insert(attempt, Transcript::default());
                }
                if let Some(t) = self.streams.get_mut(&attempt) {
                    let _added = t.push(ev);
                }
            }
        }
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
        if let Some(line) = crate::footer::happening(ev) {
            self.happenings.push(line);
            let over = self.happenings.len().saturating_sub(HAPPENINGS);
            self.happenings.drain(..over);
        }
        if let Some(attempt) = ev.attempt {
            let _added = self.streams.entry(attempt).or_default().push(ev);
        }
        let follows = self.followed(ev.task.as_str());
        let Some(o) = self.opened.as_mut().filter(|o| o.id == ev.task.as_str()) else {
            // A new attempt or a status change of a followed task: read its detail again.
            return if follows
                && matches!(
                    ev.kind,
                    EventKind::TaskStatus | EventKind::AttemptStarted | EventKind::AttemptEnded
                ) {
                vec![Cmd::Get(ev.task.to_string()), Cmd::RefreshTasks]
            } else {
                Vec::new()
            };
        };
        let added = o.transcript.push(ev);
        // Keep what the user scrolled to in place; the report counts its own lines, so
        // events arriving under it do not move it.
        if o.back > 0 && o.report.is_none() {
            o.back += added;
        }
        if matches!(
            ev.kind,
            EventKind::TaskStatus | EventKind::AttemptStarted | EventKind::AttemptEnded
        ) {
            return vec![Cmd::Get(o.id.clone()), Cmd::RefreshTasks];
        }
        Vec::new()
    }

    /// How long ago `t` was; `None` without a clock or a time.
    pub(crate) fn since(&self, t: Option<time::OffsetDateTime>) -> Option<time::Duration> {
        Some(self.now? - t?)
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn key(&mut self, k: KeyEvent) -> Vec<Cmd> {
        if k.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let quit_key = ctrl
            && (k.code == KeyCode::Char('c')
                || (k.code == KeyCode::Char('d') && self.input.text().is_empty()));
        if !quit_key {
            self.quit_armed = None;
        }
        if quit_key {
            return self.quit_key();
        }
        if self.popup.is_some() {
            self.popup_key(k.code);
            return Vec::new();
        }
        if self.offer.is_some() {
            return self.offer_key(k.code);
        }
        if k.code == KeyCode::BackTab && self.modal.is_none() {
            self.cycle_permissions();
            return Vec::new();
        }
        if ctrl && self.modal.is_none() {
            match k.code {
                KeyCode::Char('t') => {
                    self.toggle_mode();
                    return Vec::new();
                }
                KeyCode::Char('l') => {
                    self.set_layout(next_layout(self.layout));
                    return Vec::new();
                }
                KeyCode::Char('b') => {
                    self.side = !self.side;
                    return Vec::new();
                }
                // On a typed line ctrl+e moves to its end, as in a shell.
                KeyCode::Char('e')
                    if self.focus != Focus::Input || self.input.text().is_empty() =>
                {
                    self.show_happenings();
                    return Vec::new();
                }
                KeyCode::Char('o') => {
                    self.toggle_debate();
                    return Vec::new();
                }
                _ => {}
            }
        }
        if self.modal.is_some() {
            if self.since(self.modal_opened).is_some_and(|d| d < BOX_DEAF) {
                return Vec::new(); // typed before the box appeared
            }
            return self.modal_key(k);
        }
        // Every printable key belongs to the input, whatever is focused (D-047).
        let typed =
            matches!(k.code, KeyCode::Char(_)) && !ctrl && !k.modifiers.contains(KeyModifiers::ALT);
        if self.focus != Focus::Input && typed {
            self.focus = Focus::Input;
        }
        match self.focus {
            Focus::Agents => self.agents_key(k.code),
            Focus::List => self.list_key(k.code),
            Focus::Task => {
                self.task_key(k.code);
                Vec::new()
            }
            Focus::Input => self.input_key(k),
        }
    }

    /// `ctrl+c` (or `ctrl+d` on an empty input): close a box, clear the input, or —
    /// pressed twice — leave. Leaving never stops work (§3).
    fn quit_key(&mut self) -> Vec<Cmd> {
        if self.popup.take().is_some() {
            return Vec::new();
        }
        if self.modal.is_some() {
            self.dismiss_modal();
            return Vec::new();
        }
        if !self.input.text().is_empty() {
            self.input.set("");
            self.quit_armed = None;
            return Vec::new();
        }
        let armed = self.quit_armed.is_some()
            && self.since(self.quit_armed).is_none_or(|d| d <= QUIT_WINDOW);
        if armed {
            self.quit = true;
        } else {
            self.quit_armed = Some(self.now.unwrap_or(time::OffsetDateTime::UNIX_EPOCH));
            self.notice = Some(QUIT_HINT.to_owned());
        }
        Vec::new()
    }

    /// `ctrl+e`: every notable event, newest first.
    pub(crate) fn show_happenings(&mut self) {
        self.popup = Some(crate::app::Popup {
            title: "events".to_owned(),
            lines: if self.happenings.is_empty() {
                vec!["nothing notable yet".to_owned()]
            } else {
                self.happenings.iter().rev().cloned().collect()
            },
            scroll: 0,
        });
    }

    /// `ctrl+o`: the opened task's debate view instead of its events, and back.
    pub(crate) fn toggle_debate(&mut self) {
        let Some(o) = self.opened.as_mut() else {
            self.notice = Some("open a task to see its debate".to_owned());
            return;
        };
        o.debate = !o.debate;
        o.report = None;
        o.decisions = false;
        // The debate reads from the top, the events from the newest.
        o.back = if o.debate {
            o.detail
                .as_ref()
                .map_or(0, |d| crate::debate::lines(d).len())
        } else {
            0
        };
    }

    /// `/decisions`: Chef's decisions on the opened task instead of its events, and
    /// back.
    pub(crate) fn toggle_decisions(&mut self) {
        let Some(o) = self.opened.as_mut() else {
            self.notice = Some("open a task to see Chef's decisions".to_owned());
            return;
        };
        o.decisions = !o.decisions;
        o.debate = false;
        o.report = None;
        // The log reads from the top, the events from the newest.
        o.back = if o.decisions {
            o.detail
                .as_ref()
                .map_or(0, |d| crate::decisions::lines(d).len())
        } else {
            0
        };
        self.focus = Focus::Task;
    }

    /// `/report`: ask for the opened task's report, or go back to its events when it
    /// is shown.
    pub(crate) fn toggle_report(&mut self) -> Vec<Cmd> {
        let Some(o) = self.opened.as_mut() else {
            self.notice = Some("open a task to see its report".to_owned());
            return Vec::new();
        };
        if o.report.take().is_some() {
            o.back = 0;
            return Vec::new();
        }
        vec![Cmd::Report(o.id.clone())]
    }

    /// A report arrived: shown in the task pane from its top, if its task is still open.
    fn got_report(&mut self, r: Box<Report>) {
        let Some(o) = self.opened.as_mut().filter(|o| o.id == r.task.as_str()) else {
            return;
        };
        o.back = crate::report::lines(&r).len();
        o.debate = false;
        o.decisions = false;
        o.report = Some(r);
        self.focus = Focus::Task;
    }

    /// `tab` on an empty input: into the board, where the arrows move.
    pub(crate) fn enter_board(&mut self) {
        self.focus = if !self.agents().is_empty() {
            Focus::Agents
        } else if !self.tasks.is_empty() {
            Focus::List
        } else {
            self.notice = Some("nothing to move to yet: tell Chef what to build".to_owned());
            Focus::Input
        };
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn list_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        match code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                if self.selected + 1 < self.tasks.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Enter | KeyCode::Right => return self.open(),
            KeyCode::Tab if self.opened.is_some() => self.focus = Focus::Task,
            KeyCode::Tab | KeyCode::Esc => self.focus = Focus::Input,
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
        let max = if let Some(r) = &o.report {
            crate::report::lines(r).len()
        } else if o.decisions {
            o.detail
                .as_ref()
                .map_or(0, |d| crate::decisions::lines(d).len())
        } else if o.debate {
            o.detail
                .as_ref()
                .map_or(0, |d| crate::debate::lines(d).len())
        } else {
            o.transcript.len()
        };
        match code {
            KeyCode::Left => self.focus = Focus::List,
            KeyCode::Esc | KeyCode::Tab => self.focus = Focus::Input,
            KeyCode::Up => o.back = (o.back + 1).min(max),
            KeyCode::Down => o.back = o.back.saturating_sub(1),
            KeyCode::PageUp => o.back = (o.back + page).min(max),
            KeyCode::PageDown => o.back = o.back.saturating_sub(page),
            KeyCode::Home => o.back = max,
            KeyCode::End => o.back = 0,
            _ => {}
        }
    }

    /// One second passed: refresh, now and then the quota, and the status line command
    /// when it is not still running.
    fn tick(&mut self) -> Vec<Cmd> {
        self.ticks += 1;
        // The exit hint leaves with its window: a press after it only warns again (#151).
        if self.since(self.quit_armed).is_some_and(|d| d > QUIT_WINDOW) {
            self.quit_armed = None;
            if self.notice.as_deref() == Some(QUIT_HINT) {
                self.notice = None;
            }
        }
        let mut cmds = self.refresh();
        let observed = self.quota.as_ref().is_some_and(|q| !q.pools.is_empty());
        let every = if observed {
            QUOTA_EVERY
        } else {
            QUOTA_EVERY_EARLY
        };
        if !cmds.is_empty() && self.ticks.is_multiple_of(every) {
            cmds.push(Cmd::Quota);
            cmds.push(Cmd::Chef);
        }
        cmds.extend(self.prompt_waiting());
        if self.statusline.is_some() && !self.status_busy {
            self.status_busy = true;
            cmds.push(Cmd::StatusLine(crate::footer::status_input(self)));
        }
        cmds
    }

    /// Keeps the status line command's first two lines, or says why it failed.
    fn status_line_done(&mut self, out: Result<Vec<String>, String>) -> Vec<Cmd> {
        self.status_busy = false;
        self.status_extra = match out {
            Ok(lines) => lines.into_iter().take(2).collect(),
            Err(why) => vec![format!("status line: {why}")],
        };
        Vec::new()
    }

    /// The permission mode the next task starts with.
    #[must_use]
    pub fn permissions(&self) -> &str {
        self.options
            .permissions
            .as_deref()
            .unwrap_or(&self.default_permissions)
    }

    /// The workspace mode the next pipeline starts with.
    #[must_use]
    pub fn mode(&self) -> &str {
        self.options.mode.as_deref().unwrap_or("isolated")
    }

    /// `shift+tab`: the next permission mode for new tasks, as Claude Code cycles.
    fn cycle_permissions(&mut self) {
        let at = PERMISSION_CYCLE
            .iter()
            .position(|m| *m == self.permissions());
        let next = at.map_or(0, |i| (i + 1) % PERMISSION_CYCLE.len());
        self.options.permissions = Some(PERMISSION_CYCLE[next].to_owned());
    }

    /// `ctrl+t`: isolated ↔ team for new pipelines; running tasks keep theirs.
    fn toggle_mode(&mut self) {
        let next = if self.mode() == "team" {
            "isolated"
        } else {
            "team"
        };
        self.options.mode = Some(next.to_owned());
        self.notice = Some(format!(
            "new pipelines start in {next} mode; running tasks keep theirs"
        ));
    }

    /// Sets the layout and says so.
    pub(crate) fn set_layout(&mut self, layout: Layout) {
        self.layout = layout;
        self.notice = Some(format!("layout: {layout}"));
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn agents_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        let count = self.agents().len();
        let at = self.cell_index(count);
        match code {
            KeyCode::Left | KeyCode::Up => {
                self.cell = at.saturating_sub(1);
            }
            KeyCode::Right | KeyCode::Down => {
                self.cell = (at + 1).min(count.saturating_sub(1));
            }
            // The strip under the conversation opens the board, the board one agent.
            KeyCode::Enter if count > 0 && !self.board => self.board = true,
            KeyCode::Enter if count > 0 => self.zoom = true,
            KeyCode::Esc if self.zoom => self.zoom = false,
            KeyCode::Esc if self.board => self.board = false,
            KeyCode::Esc => self.focus = Focus::Input,
            KeyCode::Tab => self.focus = Focus::List,
            _ => {}
        }
        Vec::new()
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
        if let Some(old) = self.opened.take()
            && !self.followed(&old.id)
        {
            // A task the centre follows stays watched.
            self.watching.remove(&old.id);
            cmds.push(Cmd::Unwatch(old.id));
        }
        self.opened = Some(Opened {
            id: id.clone(),
            detail: None,
            transcript: Transcript::default(),
            back: 0,
            debate: false,
            report: None,
            decisions: false,
        });
        self.notice = None;
        if self.watching.insert(id.clone()) {
            cmds.push(Cmd::Watch(id.clone()));
        } else {
            // Already watched for the centre: the task pane needs the replay too.
            cmds.push(Cmd::Unwatch(id.clone()));
            cmds.push(Cmd::Watch(id.clone()));
        }
        cmds.push(Cmd::Get(id));
        cmds
    }
}

/// The layout `ctrl+l` switches to.
const fn next_layout(l: Layout) -> Layout {
    match l {
        Layout::Grid => Layout::Tabs,
        Layout::Tabs => Layout::List,
        Layout::List => Layout::Grid,
    }
}
