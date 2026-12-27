//! The TUI's state and how it changes (D-043): `update` turns a message into new state
//! and the daemon calls to make. No I/O happens here.

use std::collections::{BTreeMap, BTreeSet};

use crossterm::event::KeyEvent;
use openchef_api::{DecideParams, PlanResult, QuotaResult, Report, TaskDetail, TaskWire};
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
    /// Each agent CLI as detected on this computer.
    Clis(Box<crate::clis::Detected>),
    /// The daemon did not check the CLIs, and why: they are detected here instead.
    ClisUnchecked(String),
    /// A task's past events, for the events box.
    Past(Vec<Event>),
    /// Chef's message was copied, and how: only this says so (#624).
    Copied(String),
    /// A left click at a column and row.
    Click(u16, u16),
    /// The wheel turned: up when true.
    Scroll(bool),
    /// Text was pasted (R6.6): it goes into the input and never submits.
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
        /// The branch open there, for the top bar.
        branch: Option<String>,
    },
    /// The projects worked in, for the top bar's menu.
    Projects(Vec<openchef_api::ProjectWire>),
    /// The `/model` matrix.
    Settings(Box<openchef_api::SettingsWire>),
    /// What each CLI lists now, for the open `/model`.
    Listed(Vec<openchef_api::ListingWire>),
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
    /// What Chef's memory holds, for `/memory` (#334).
    Memory(Box<openchef_api::MemoryWire>),
    /// `config.toml` could not be read for `/settings`: the daemon's reason (#483).
    ConfigFailed(String),
    /// `/settings` saved into `config.toml`, then reloaded by the daemon (#148): what
    /// took effect, or why the reload failed.
    ConfigSaved {
        /// The file's values after the save.
        config: Box<openchef_api::ConfigWire>,
        /// `config/reload`'s answer.
        reload: Result<openchef_api::ReloadWire, String>,
    },
    /// Whether this machine can sandbox, for `/sandbox`.
    SandboxCheck(Box<openchef_api::SandboxCheckWire>),
    /// The sandbox mode was saved: on or off (D-067).
    SandboxSet(bool),
    /// The away switch as read (D-079).
    Away(openchef_api::AwayWire),
    /// The away switch as `/away` or the "turn it off?" box set it.
    AwaySet(openchef_api::AwayWire),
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
    /// What the user said to Chef was not taken: the text and why.
    ChatRefused {
        /// The message.
        text: String,
        /// The reason, for the user.
        why: String,
    },
    /// Calls that waited when the connection was gone and must not run later.
    Unsent(Vec<Cmd>),
    /// A daemon call failed; the message is for the user.
    Failed(String),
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
    /// What a task changed.
    Diff(openchef_api::TaskDiff),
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
    /// Ask the daemon to check the agent CLIs (versions, sign-in, each ACP agent's
    /// handshake), beside the other calls (#575).
    Clis,
    /// Detect the agent CLIs here, off the input loop, when the daemon cannot (why).
    ClisHere(String),
    /// Read one task's past events without following it.
    Past(String),
    /// Read one task's detail.
    Get(String),
    /// Watch a task, replaying its past events.
    Watch(String),
    /// Stop watching a task.
    Unwatch(String),
    /// Cancel a task.
    Cancel(String),
    /// Retry a task.
    Retry(String),
    /// Merge a done task into the user's branch.
    Merge(String),
    /// Read a task's report (§21.4).
    Report(String),
    /// Read what a task changed (#601).
    Diff(String),
    /// Read the pools' quota.
    Quota,
    /// Read Chef's state.
    Chef,
    /// List the pending requests.
    RefreshApprovals,
    /// Show this folder's requests: what Chef allows there waits for the user (D-068).
    WatchApprovals(String),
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
    /// Read what each CLI lists, keeping the edits of the open `/model`.
    GetListed,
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
        /// The user's current `/agent`, `/mode`, `/importance`, `/permissions` (#147).
        choices: openchef_api::ChatChoices,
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
    /// The projects worked in, seen from this folder, for the top bar's menu.
    Projects(String),
    /// Read the `/settings` values from `config.toml`.
    GetConfig,
    /// Read what Chef's memory holds, for `/memory` (#334).
    GetMemory,
    /// Forget one lesson, then read the memory again.
    ForgetLesson(i64),
    /// Turn Chef's memory on or off, then read it again.
    SetMemory(bool),
    /// Write the `/settings` values into `config.toml`.
    SetConfig(Box<openchef_api::ConfigWire>),
    /// Turns one CLI on or off (D-131).
    SwitchCli(openchef_api::CliSwitchWire),
    /// Ask whether this machine can sandbox.
    SandboxCheck,
    /// Save the sandbox mode for new tasks (`[sandbox] default`, D-067).
    SetSandbox(bool),
    /// Read the away switch (D-079).
    Away,
    /// Set the away switch.
    SetAway(openchef_api::AwayWire),
    /// Stop the turn Chef works on (`chef/interrupt`).
    StopChef,
    /// Choose the runtime Chef runs on from its next turn (`chef/set`); `None` gives
    /// the choice back to the router.
    SetChef(Option<String>),
    /// Run the custom status line command with this JSON on its stdin (handled by the
    /// session, not the daemon).
    StatusLine(String),
    /// Keep a submitted line in the history file (handled by the session).
    Remember(String),
    /// Put this text on the terminal's clipboard with OSC 52 (handled by the session).
    Copy(String),
    /// Open this page in the browser (handled by the session).
    OpenPage(std::path::PathBuf),
    /// Find out what kind of folder this is (it runs git; handled by the session off
    /// the input loop, #105).
    FolderKind(String),
    /// Start the daemon the user stopped, then dial it (`/start`, #606; handled by the
    /// session).
    StartDaemon,
}

impl Cmd {
    /// A call that changes something for the user (says, decides, cancels, switches),
    /// as opposed to a read that the next connection makes again.
    pub(crate) fn acts(&self) -> bool {
        matches!(
            self,
            Self::ChatSend { .. }
                | Self::Cancel(_)
                | Self::Retry(_)
                | Self::Merge(_)
                | Self::Decide(_)
                | Self::ApprovePlan(_)
                | Self::RejectPlan(_)
                | Self::EditPlan { .. }
                | Self::SavePlan(_)
                | Self::SetSettings { .. }
                | Self::SetConfig(_)
                | Self::ForgetLesson(_)
                | Self::SetMemory(_)
                | Self::SwitchCli(_)
                | Self::SetSandbox(_)
                | Self::SetAway(_)
                | Self::SetChef(_)
                | Self::StopChef
        )
    }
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
    /// A `▾` menu of the line under the input; `at` is the highlighted value.
    Menu {
        /// The setting it changes.
        row: crate::quick::Row,
        /// The highlighted value.
        at: usize,
    },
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
        /// The open list of models for the cell (`m`): the highlighted one.
        picking: Option<usize>,
    },
    /// The top bar's project menu and the highlighted row.
    Projects {
        /// The projects, last used first.
        list: Vec<openchef_api::ProjectWire>,
        /// The highlighted one; past the last is "Open a folder…".
        at: usize,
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
    /// `/memory`: what Chef learned (#334).
    Memory {
        /// What it holds, once read.
        data: Option<Box<openchef_api::MemoryWire>>,
        /// The selected row: the switch, then the lessons.
        row: usize,
    },
    /// `/sandbox`: the machine's check, once read, and the highlighted choice.
    Sandbox {
        /// Whether this machine can sandbox.
        check: Option<openchef_api::SandboxCheckWire>,
        /// 0 "Yes, switch", 1 "No, keep".
        choice: usize,
    },
    /// `/quick` (#383): the often-changed settings; the selected row and the `/model`
    /// matrix, once read, for the profile.
    Quick {
        /// The selected row.
        row: usize,
        /// The matrix (`[models] profile`).
        settings: Option<Box<openchef_api::SettingsWire>>,
    },
    /// "You are away. Turn it off?" on the first message sent while away (D-079).
    Away {
        /// 0 "Yes", 1 "No".
        choice: usize,
    },
    /// A pipeline's plan.
    Plan {
        /// The task.
        id: String,
        /// The plan, once read.
        plan: Option<Box<PlanResult>>,
        /// Lines of the plan scrolled down (pgup pgdn).
        scroll: usize,
        /// The highlighted choice: approve, edit, or tell Chef (#421).
        choice: usize,
        /// What the user tells Chef, typed with the third choice highlighted.
        note: crate::input::Line,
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
    /// Its lines are a patch: added, removed and place lines have their colour.
    pub diff: bool,
    /// Lines scrolled down.
    pub scroll: usize,
}

/// What a task changed, in a box. A patch is another program's text: tabs become
/// spaces and control characters are dropped.
fn changes_popup(d: &openchef_api::TaskDiff) -> Popup {
    let lines: Vec<String> = d
        .patch
        .lines()
        .map(|l| {
            l.replace('\t', "    ")
                .chars()
                .filter(|c| !c.is_control())
                .collect()
        })
        .collect();
    Popup {
        title: format!("changes of task {}", d.task),
        lines: if lines.is_empty() {
            vec!["This task changed no file.".to_owned()]
        } else {
            lines
        },
        diff: true,
        scroll: 0,
    }
}

/// How a connect error starts when the TUI could not start the daemon; the rest is
/// why, shown as the notice instead of the start-again hint (#483).
pub const NOT_STARTED: &str = "the OpenChef service did not start: ";

/// The end of a notice about a daemon that is not running: a click on it, like
/// `/start`, starts the daemon (#606).
pub const START_IT: &str = "Start it";

/// The notice while the daemon the user asked for starts.
const STARTING: &str = "starting the OpenChef service…";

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

impl Opened {
    /// The debate and Chef's decisions read from the top, the events from the newest.
    fn show_top(&mut self) {
        let lines = |d: &TaskDetail| {
            if self.debate {
                crate::debate::lines(d).len()
            } else if self.decisions {
                d.chef.len().max(1)
            } else {
                0
            }
        };
        self.back = self.detail.as_ref().map_or(0, lines);
    }
}

/// A notable event as the events line and its box show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Happening {
    /// When it happened.
    pub at: time::OffsetDateTime,
    /// Its line, with the local time.
    pub line: String,
}

/// The whole TUI state.
#[derive(Debug, Clone, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent screen switches, not a state machine"
)]
pub struct App {
    /// Where the last frame drew what can be clicked.
    pub hits: crate::click::Hits,
    /// The agent CLIs as last detected; `None` while a check runs.
    pub clis: Option<crate::clis::Detected>,
    /// The CLIs screen is open.
    pub clis_open: bool,
    /// The selected CLI there; a short terminal scrolls to it (#645).
    pub cli_at: usize,
    /// Which CLIs are on (`[clis] off`, D-131), as the daemon last said.
    pub cli_switches: Vec<openchef_api::CliSwitchWire>,
    /// How many CLIs the last frame had, to stop at the last one.
    pub clis_count: std::cell::Cell<usize>,
    /// This folder's latest conversations, for the home screen.
    pub earlier: Vec<openchef_api::ConversationWire>,
    /// How many lists of conversations asked for the home screen are still to come:
    /// those go to the home screen, never into a `/resume` box. Answers come in the
    /// order the calls went out.
    pub earlier_asked: u8,
    /// "Stop this task" was clicked once: the agent view asks to be sure.
    pub stop_asked: bool,
    /// Work was chosen: every task in the centre.
    pub work: bool,
    /// The CLIs screen's row whose details show.
    pub cli_row: Option<usize>,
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
    /// The user asked to start the daemon and it has not answered yet (#606).
    pub starting: bool,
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
    /// The plan whose note just went to Chef (#421): Chef's answer opens its box again.
    pub plan_told: Option<String>,
    /// What kind of folder requests run in (D-049), for the empty screen.
    pub cwd_kind: Option<String>,
    /// The branch open in that folder, read again every few seconds.
    pub cwd_branch: Option<String>,
    /// Where submitted lines are kept across sessions; `None` keeps them in memory.
    pub history_file: Option<std::path::PathBuf>,
    /// Options of new tasks.
    pub options: Options,
    /// The directory new tasks run on (the TUI's working directory, or `/cd`).
    pub cwd: String,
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
    /// The tasks whose past events were read for the events box.
    pub past_read: BTreeSet<String>,
    /// The focused agent (index into [`App::agents`]).
    pub cell: usize,
    /// The focused agent fills the centre.
    pub zoom: bool,
    /// Sandbox mode: the tasks the TUI starts run in the sandbox (D-067).
    pub sandbox: bool,
    /// The away switch, once read (D-079).
    pub away: Option<openchef_api::AwayWire>,
    /// The "turn it off?" box was shown since away last turned on.
    pub away_asked: bool,
    /// When the user was last here since away turned on in this TUI.
    pub away_here: Option<time::OffsetDateTime>,
    /// The agents' board (the grid, tabs or list) replaces the conversation: `enter`
    /// on the strip under it (R7.O4).
    pub board: bool,
    /// The conversation with Chef in the centre (R7.O4).
    pub chat: crate::chat::Chat,
    /// The time now, set by the runtime before each update; countdowns use it.
    pub now: Option<time::OffsetDateTime>,
    /// The configured agents, which `/agent` accepts (#318); empty accepts any name.
    pub agent_names: Vec<String>,
    /// The user's UTC offset, read at start; event times are shown in it (#316).
    pub local_offset: time::UtcOffset,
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
    /// The shown request's id and how far its box is scrolled (pgup pgdn, #370).
    pub request_scroll: (i64, usize),
    /// The furthest that box scrolls, as last drawn: the key handler does not know the
    /// width the request wraps at.
    pub request_scroll_max: std::cell::Cell<usize>,
    /// The plan box's furthest scroll and the rows it gives the plan, as last drawn.
    pub plan_scroll: std::cell::Cell<(usize, usize)>,
    /// The conversation's furthest scroll and its page, as last drawn.
    pub chat_scroll: std::cell::Cell<(usize, usize)>,
    /// The popup's furthest scroll and its page, as last drawn: its lines wrap (#591).
    pub popup_scroll: std::cell::Cell<(usize, usize)>,
    /// The rows that box gives the request, as last drawn: pgup and pgdn step by them
    /// (#393).
    pub request_page: std::cell::Cell<usize>,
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
    pub happenings: Vec<Happening>,
}

/// The most notable events kept for `ctrl+e`.
pub const HAPPENINGS: usize = 50;

/// How many of the newest tasks have their past read for the events box.
const PAST_TASKS: usize = 5;
/// The events box's title.
const EVENTS_TITLE: &str = "events";

/// Permission modes `shift+tab` cycles through, as Claude Code (§9.1); `dontAsk` and
/// `bypassPermissions` come only from flags or settings.
pub const PERMISSION_CYCLE: [&str; 4] = ["manual", "acceptEdits", "plan", "auto"];

/// Ticks between two looks at the folder's branch: the user switches it elsewhere.
const BRANCH_EVERY: u64 = 10;
/// Ticks between two quota refreshes.
pub const QUOTA_EVERY: u64 = 15;

/// Ticks between two quota refreshes while no pool has been observed yet.
pub const QUOTA_EVERY_EARLY: u64 = 3;

/// The second `ctrl+c` must come within this long of the first.
pub(crate) const QUIT_WINDOW: time::Duration = time::Duration::seconds(2);

/// A box opens by itself only after the input was left alone this long.
pub(crate) const IDLE_BEFORE_BOX: time::Duration = time::Duration::seconds(1);

/// What `ctrl+c` on an empty input says first.
pub const QUIT_HINT: &str = "press ctrl+c again to exit (tasks keep running)";

impl Default for App {
    fn default() -> Self {
        Self {
            hits: crate::click::Hits::default(),
            clis: None,
            clis_open: false,
            cli_at: 0,
            cli_switches: Vec::new(),
            clis_count: std::cell::Cell::new(0),
            earlier: Vec::new(),
            earlier_asked: 0,
            stop_asked: false,
            work: false,
            cli_row: None,
            tasks: Vec::new(),
            selected: 0,
            focus: Focus::Input,
            opened: None,
            link: Link::Connecting,
            starting: false,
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
            plan_told: None,
            cwd_kind: None,
            cwd_branch: None,
            history_file: None,
            options: Options::default(),
            cwd: String::new(),
            popup: None,
            approvals: Vec::new(),
            modal: None,
            layout: Layout::Grid,
            side: true,
            details: BTreeMap::new(),
            streams: BTreeMap::new(),
            watching: BTreeSet::new(),
            past_read: BTreeSet::new(),
            cell: 0,
            zoom: false,
            sandbox: false,
            away: None,
            away_asked: false,
            away_here: None,
            board: false,
            chat: crate::chat::Chat::default(),
            now: None,
            agent_names: Vec::new(),
            local_offset: time::UtcOffset::UTC,
            ticks: 0,
            quota: None,
            chef: None,
            quota_popup: false,
            chef_popup: false,
            request_scroll: (0, 0),
            request_scroll_max: std::cell::Cell::new(0),
            plan_scroll: std::cell::Cell::new((0, 1)),
            chat_scroll: std::cell::Cell::new((0, 1)),
            popup_scroll: std::cell::Cell::new((0, 1)),
            request_page: std::cell::Cell::new(1),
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
    pub(crate) fn page(&self) -> usize {
        usize::from(self.rows.saturating_sub(8)).max(1)
    }

    /// A new connection: everything is read again; it has no watches, so the opened
    /// task's is re-established.
    fn connected(&mut self) -> Vec<Cmd> {
        self.link = Link::Up;
        self.starting = false;
        self.notice = None;
        self.watching.clear();
        let mut cmds = vec![
            Cmd::RefreshTasks,
            Cmd::RefreshApprovals,
            Cmd::Quota,
            Cmd::Chef,
            Cmd::Away,
            Cmd::GetConfig,
            Cmd::WatchApprovals(self.cwd.clone()),
        ];
        if self.clis.is_none() {
            // Once a session: the bottom line says when a CLI needs a look.
            cmds.push(Cmd::Clis);
        }
        if let Some(o) = &self.opened {
            self.watching.insert(o.id.clone());
            cmds.push(Cmd::Watch(o.id.clone()));
            cmds.push(Cmd::Get(o.id.clone()));
        }
        cmds.extend(self.chat_connected());
        cmds
    }

    /// The daemon is gone: what it showed goes with it, so nothing looks live (#319).
    /// A reconnect reads it all again. The TUI starts the daemon itself only when it
    /// opens; later the notice offers to (#606).
    fn disconnected(&mut self, why: String) -> Vec<Cmd> {
        self.approvals.clear();
        self.details.clear();
        self.chef = None;
        if matches!(
            self.modal,
            Some(Modal::Approvals { .. } | Modal::Plan { .. })
        ) {
            self.modal = None;
            self.modal_opened = None;
        }
        self.notice = Some(match why.strip_prefix(NOT_STARTED) {
            // Why it did not start is what the user can act on (#483).
            Some(cause) => format!("{cause} · fix it, then: {START_IT}"),
            None => format!("The OpenChef service is not running · {START_IT}"),
        });
        self.link = Link::Down(why);
        self.starting = false;
        Vec::new()
    }

    /// The notice ends in [`START_IT`], to click: the daemon is not running and the user
    /// has not asked to start it yet.
    pub(crate) fn offers_start(&self) -> bool {
        !self.starting
            && matches!(self.link, Link::Down(_))
            && self
                .notice
                .as_deref()
                .is_some_and(|n| n.ends_with(START_IT))
    }

    /// `/start` and the notice's [`START_IT`]: starts a daemon that is not running. The
    /// TUI never does it unasked, so a daemon the user stopped stays stopped (#606).
    pub(crate) fn start_daemon(&mut self) -> Vec<Cmd> {
        if self.starting {
            return Vec::new();
        }
        if !matches!(self.link, Link::Down(_)) {
            self.notice = Some("the OpenChef service is running".into());
            return Vec::new();
        }
        self.starting = true;
        self.notice = Some(STARTING.into());
        vec![Cmd::StartDaemon]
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
        self.past(events)
    }

    /// The mouse wheel moves what lies on top (#591): the model list, the CLIs
    /// screen (#645), a popup, else the chat.
    pub(crate) fn wheel(&mut self, up: bool) -> Vec<Cmd> {
        if matches!(self.modal, Some(Modal::Model { .. })) {
            let key = if up {
                crossterm::event::KeyCode::Up
            } else {
                crossterm::event::KeyCode::Down
            };
            return self.key(KeyEvent::from(key));
        }
        if self.clis_open && self.modal.is_none() {
            self.scroll_clis(up, 1);
        } else if self.popup.is_some() {
            self.scroll_popup(up);
        } else {
            self.scroll_chat(up);
        }
        Vec::new()
    }

    /// Applies `msg` and returns the daemon calls it needs.
    pub fn update(&mut self, msg: Msg) -> Vec<Cmd> {
        let by_user = matches!(msg, Msg::Key(_) | Msg::Paste(_) | Msg::Click(..));
        let cmds = self.handle(msg);
        if by_user && matches!(self.link, Link::Down(_)) {
            self.hold_back(cmds)
        } else {
            cmds
        }
    }

    /// While the service is down, what the user asks for is not queued: it would run
    /// whenever the service is back, maybe hours later (#704). A message goes back into
    /// the input, and the notice still offers to start the service.
    fn hold_back(&mut self, cmds: Vec<Cmd>) -> Vec<Cmd> {
        let (held, rest): (Vec<Cmd>, Vec<Cmd>) = cmds.into_iter().partition(Cmd::acts);
        if held.is_empty() {
            return rest;
        }
        let why = format!("The OpenChef service is not running, so nothing was sent · {START_IT}");
        self.notice = Some(why.clone());
        for c in held {
            if let Cmd::ChatSend { text, .. } = c {
                self.chat_refused(&text, why.clone());
            }
        }
        rest
    }

    fn handle(&mut self, msg: Msg) -> Vec<Cmd> {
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
            Msg::Click(column, row) => self.click(column, row),
            Msg::Clis(list) => {
                self.clis = Some(*list);
                Vec::new()
            }
            Msg::ClisUnchecked(why) => vec![Cmd::ClisHere(why)],
            Msg::Scroll(up) => self.wheel(up),
            Msg::Tick => self.tick(),
            Msg::Settings(s) => self.got_settings(*s),
            Msg::Listed(l) => self.got_listed(l),
            Msg::ChatSent(s) => self.chat_sent(*s),
            Msg::Chat(c) => self.chat_history(*c),
            Msg::ChatMessage(m) => self.chat_message(*m),
            Msg::Conversations { list, resume } => self.got_conversations(list, resume),
            Msg::Config(c) => self.got_config(*c),
            Msg::Memory(m) => self.got_memory(m),
            Msg::ConfigFailed(why) => self.config_failed(&why),
            Msg::ConfigSaved { config, reload } => self.config_saved(*config, reload),
            Msg::SandboxCheck(w) => self.got_sandbox_check(*w),
            Msg::SandboxSet(on) => self.sandbox_saved(on),
            Msg::Away(w) => self.got_away(w),
            Msg::AwaySet(w) => self.away_saved(w),
            Msg::StatusLine(out) => self.status_line_done(out),
            Msg::FolderKind { dir, kind, branch } => self.got_folder(&dir, kind, branch),
            Msg::Projects(list) => self.got_projects(list),
            Msg::Connected => self.connected(),
            Msg::Disconnected(why) => self.disconnected(why),
            Msg::Tasks(tasks) => {
                self.set_tasks(tasks);
                self.leave_empty_board();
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
            Msg::Past(events) => self.past(&events),
            Msg::WatchEnded { id, reason } => {
                self.watching.remove(&id);
                if self.opened.as_ref().is_some_and(|o| o.id == id) {
                    self.notice = Some(format!("stopped following {id}: {reason}"));
                }
                Vec::new()
            }
            Msg::ChatRefused { text, why } => self.chat_refused(&text, why),
            Msg::Unsent(cmds) => self.hold_back(cmds),
            Msg::Failed(told) | Msg::Copied(told) => {
                self.notice = Some(told);
                Vec::new()
            }
            Msg::Acted(text) => {
                self.notice = Some(text);
                self.refresh()
            }
            Msg::Quota(q) => self.got_quota(*q),
            Msg::Chef(c) => {
                if std::mem::take(&mut self.chef_popup) {
                    self.popup = Some(crate::prompting::chef_popup(&c));
                }
                self.chef_seen(&c.state);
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
            Msg::Diff(d) => self.got_changes(&d),
            Msg::Edited { id, result } => self.edited(&id, result),
        }
    }

    /// After the list: keys never stay on a board without work.
    fn leave_empty_board(&mut self) {
        // Nothing is left to watch: the keys go back to the input. Between two
        // steps no agent runs either, but the task is open and the board stays.
        if self.tasks.iter().all(|t| openchef_api::finished(&t.status)) {
            if self.focus == Focus::Agents {
                self.focus = Focus::Input;
            }
            self.board = false;
            self.zoom = false;
        }
    }

    /// A fresh reading of the quota, for the right column and `/quota`'s box.
    fn got_quota(&mut self, q: QuotaResult) -> Vec<Cmd> {
        // A box closed before the fresh reading came stays closed.
        let open = self
            .popup
            .as_ref()
            .is_some_and(|p| p.title == crate::prompting::QUOTA);
        if std::mem::take(&mut self.quota_popup) && open {
            self.popup = Some(crate::prompting::quota_popup(
                &q,
                self.now,
                self.local_offset,
            ));
        }
        self.quota = Some(q);
        Vec::new()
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
            let first = o.detail.replace(d).is_none();
            if first && (o.debate || o.decisions) {
                o.show_top();
            }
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
        let mut cmds = self.plan_edited(ev);
        cmds.extend(self.task_event(ev));
        cmds
    }

    /// The open plan box reads its plan again once the plan changes (#462): Chef's
    /// answer may reopen the box before its edit lands, and the CLI edits it too.
    fn plan_edited(&self, ev: &Event) -> Vec<Cmd> {
        // shortcut: matches the engine's notice text; a dedicated event kind would be
        // sturdier if more clients need it.
        let edited = ev.kind == EventKind::Notice
            && ev
                .message
                .as_deref()
                .is_some_and(|m| m.starts_with("plan edited by "));
        match &self.modal {
            Some(Modal::Plan { id, .. }) if edited && id == ev.task.as_str() => {
                vec![Cmd::GetPlan(id.clone())]
            }
            _ => Vec::new(),
        }
    }

    /// Keeps the notable ones of `events`, each once and in time order: a watch replays a
    /// task's past, also what this session saw live (#626).
    fn remember<'a>(&mut self, events: impl IntoIterator<Item = &'a Event>) {
        for ev in events {
            let Some(line) = crate::footer::happening(ev, self.local_offset) else {
                continue;
            };
            let new = Happening { at: ev.at, line };
            let after = self.happenings.partition_point(|h| h.at <= new.at);
            let seen = self.happenings[..after]
                .iter()
                .rev()
                .take_while(|h| h.at == new.at)
                .any(|h| *h == new);
            if !seen {
                self.happenings.insert(after, new);
            }
        }
        let over = self.happenings.len().saturating_sub(HAPPENINGS);
        self.happenings.drain(..over);
    }

    fn task_event(&mut self, ev: &Event) -> Vec<Cmd> {
        self.remember([ev]);
        if let Some(attempt) = ev.attempt {
            let _added = self.streams.entry(attempt).or_default().push(ev);
        }
        // "its steps run" is over once they do not.
        if ev.kind == EventKind::TaskStatus && ev.status.as_deref() != Some("running") {
            let plan = format!("plan of {} ", ev.task);
            drop(self.notice.take_if(|n| n.starts_with(&plan)));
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

    /// `ctrl+e`: every notable event, newest first. The newest tasks that are not followed
    /// have their past read once: they ended or stopped before this TUI opened (#626).
    pub(crate) fn show_happenings(&mut self) -> Vec<Cmd> {
        self.popup = Some(Popup {
            title: EVENTS_TITLE.to_owned(),
            lines: self.happening_lines(),
            diff: false,
            scroll: 0,
        });
        let mut newest: Vec<&TaskWire> = self.tasks.iter().collect();
        newest.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let unread: Vec<String> = newest
            .into_iter()
            .take(PAST_TASKS)
            .map(|t| t.id.clone())
            .filter(|id| !self.watching.contains(id) && !self.past_read.contains(id))
            .collect();
        self.past_read.extend(unread.iter().cloned());
        unread.into_iter().map(Cmd::Past).collect()
    }

    fn happening_lines(&self) -> Vec<String> {
        if self.happenings.is_empty() {
            return vec!["nothing notable yet".to_owned()];
        }
        let newest_first = self.happenings.iter().rev();
        newest_first.map(|h| h.line.clone()).collect()
    }

    /// A task's past events join the list, and the open box shows them.
    fn past(&mut self, events: &[Event]) -> Vec<Cmd> {
        self.remember(events);
        let lines = self.happening_lines();
        if let Some(p) = self.popup.as_mut().filter(|p| p.title == EVENTS_TITLE) {
            p.lines = lines;
        }
        Vec::new()
    }

    /// `ctrl+o`: the opened task's debate view instead of its events, and back.
    pub(crate) fn toggle_debate(&mut self) -> Vec<Cmd> {
        let cmds = self.open_newest();
        if let Some(o) = self.opened.as_mut() {
            o.debate = !o.debate;
            o.report = None;
            o.decisions = false;
            o.show_top();
        }
        cmds
    }

    /// `/decisions`: Chef's decisions on the opened task instead of its events, and
    /// back.
    pub(crate) fn toggle_decisions(&mut self) -> Vec<Cmd> {
        let cmds = self.open_newest();
        if let Some(o) = self.opened.as_mut() {
            o.decisions = !o.decisions;
            o.debate = false;
            o.report = None;
            o.show_top();
            self.focus = Focus::Task;
        }
        cmds
    }

    /// `/report`: ask for the opened task's report, or go back to its events when it
    /// is shown.
    pub(crate) fn toggle_report(&mut self) -> Vec<Cmd> {
        let mut cmds = self.open_newest();
        let Some(o) = self.opened.as_mut() else {
            return cmds;
        };
        if o.report.take().is_some() {
            o.back = 0;
            return Vec::new();
        }
        cmds.push(Cmd::Report(o.id.clone()));
        cmds
    }

    /// For the task views: with no task open, opens the selected one, the newest at
    /// first; a notice when there is none.
    fn open_newest(&mut self) -> Vec<Cmd> {
        if self.opened.is_some() {
            return Vec::new();
        }
        let cmds = self.open();
        if self.opened.is_none() {
            self.notice = Some("no task here yet".to_owned());
        }
        cmds
    }

    /// What a task changed arrived (#601): shown in a box.
    fn got_changes(&mut self, d: &openchef_api::TaskDiff) -> Vec<Cmd> {
        self.popup = Some(changes_popup(d));
        Vec::new()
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

    /// `↓` on an empty input, or `/view`: the running agents' live board.
    pub(crate) fn open_view(&mut self) {
        if self.agents().is_empty() {
            self.notice = Some("no agent works now; tab opens a finished task".to_owned());
        } else {
            self.focus = Focus::Agents;
            self.board = true;
        }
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

    /// One second passed: refresh, now and then the quota, and the status line command
    /// when it is not still running.
    /// What the folder is; an answer for a folder the user has left since is stale.
    fn got_folder(&mut self, dir: &str, kind: String, branch: Option<String>) -> Vec<Cmd> {
        if dir == self.cwd {
            self.cwd_kind = Some(kind);
            self.cwd_branch = branch;
        }
        Vec::new()
    }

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
        if !cmds.is_empty() && self.lists_are_read() {
            cmds.push(Cmd::GetListed);
        }
        let observed = self.quota.as_ref().is_some_and(|q| !q.pools.is_empty());
        let every = if observed {
            QUOTA_EVERY
        } else {
            QUOTA_EVERY_EARLY
        };
        if !cmds.is_empty() && self.ticks.is_multiple_of(every) {
            cmds.push(Cmd::Quota);
            cmds.push(Cmd::Chef);
            cmds.push(Cmd::Away);
            if matches!(self.modal, Some(Modal::Quick { .. })) {
                // A change Chef or another window made shows up in the open panel.
                cmds.extend([Cmd::GetSettings, Cmd::GetConfig]);
            }
        } else if !cmds.is_empty() && self.chat.waiting.is_some() && self.ticks.is_multiple_of(2) {
            cmds.push(Cmd::Chef);
        }
        cmds.extend(self.prompt_waiting());
        if !self.cwd.is_empty() && self.ticks.is_multiple_of(BRANCH_EVERY) {
            cmds.push(Cmd::FolderKind(self.cwd.clone()));
        }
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
    pub(crate) fn cycle_permissions(&mut self) {
        let at = PERMISSION_CYCLE
            .iter()
            .position(|m| *m == self.permissions());
        let next = at.map_or(0, |i| (i + 1) % PERMISSION_CYCLE.len());
        self.options.permissions = Some(PERMISSION_CYCLE[next].to_owned());
    }

    /// `ctrl+t`: isolated ↔ team for new pipelines; running tasks keep theirs.
    pub(crate) fn toggle_mode(&mut self) {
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

    /// Opens the selected task: watch it (and stop watching the previous one).
    pub(crate) fn open(&mut self) -> Vec<Cmd> {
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
