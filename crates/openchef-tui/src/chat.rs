//! The office (R7.O4, D-059): the centre is a conversation with Chef. What the user
//! types goes to Chef; Chef answers in the same conversation. One conversation per
//! folder at a time: each start opens a new one, `/resume` picks an earlier one,
//! `openchef --continue` reopens the last one, `/new` starts again.

use crossterm::event::KeyCode;
use openchef_api::{ChatSent, ChatWire, ConversationWire, MessageWire};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::{App, Cmd, Modal};

/// The conversation shown in the centre.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chat {
    /// The conversation; `None` until the first message opens one.
    pub id: Option<i64>,
    /// Its messages, oldest first.
    pub messages: Vec<MessageWire>,
    /// `openchef --continue`: reopen the folder's last conversation once connected.
    pub continue_last: bool,
    /// A message is on its way to Chef: the next answer to it opens the conversation.
    pub sending: bool,
    /// Reopened by `--continue` or `/resume`: its history brings back the user's
    /// choices there. A reconnect's history does not, so a choice made since stays.
    pub restore: bool,
    /// Its project's short name, for the header (#422).
    pub project: String,
    /// The folder of its project: only messages from there belong to it.
    pub folder: String,
    /// The name Chef gave it; `title` stands in until then.
    pub name: Option<String>,
    /// The start of its first message.
    pub title: String,
    /// Rows scrolled up from the newest (`pgup`); 0 follows the conversation.
    pub back: usize,
    /// The user's last message has reached Chef and has no answer yet.
    pub waiting: Option<Waiting>,
}

/// The wait for Chef's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waiting {
    /// When it began; `None` without a clock.
    pub since: Option<time::OffsetDateTime>,
    /// Chef was seen working since then: idle again means it is done, answer or not.
    pub worked: bool,
}

impl Chat {
    /// What the header shows of `c`.
    fn about(&mut self, c: &ConversationWire) {
        self.project.clone_from(&c.project);
        self.folder.clone_from(&c.folder);
        self.name.clone_from(&c.name);
        self.title.clone_from(&c.title);
    }

    /// The conversation's name, or its title until Chef names it; empty before one.
    #[must_use]
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.title)
    }

    /// Adds `m` unless it is there already (the sender's copy and the watch's).
    fn add(&mut self, m: MessageWire) {
        if self.messages.iter().all(|old| old.id != m.id) {
            let at = self.messages.partition_point(|old| old.id < m.id);
            self.messages.insert(at, m);
        }
    }
}

/// How many earlier conversations the home screen lists.
const EARLIER: usize = 5;

impl App {
    /// What the user typed, said to Chef in the open conversation (a new one first).
    pub(crate) fn say(&mut self, text: String) -> Vec<Cmd> {
        // The answer comes in the conversation: it must be on screen.
        self.clis_open = false;
        self.say_in(self.chat.id, text)
    }

    /// `text` said to Chef in `conversation`; its answer opens that conversation here.
    pub(crate) fn say_in(&mut self, conversation: Option<i64>, text: String) -> Vec<Cmd> {
        self.chat.sending = true;
        self.chat.back = 0;
        // Who talks to Chef sees the answer, not the agents' board in front of it.
        self.board = false;
        self.zoom = false;
        self.ask_away();
        vec![Cmd::ChatSend {
            dir: self.cwd.clone(),
            conversation,
            text,
            choices: openchef_api::ChatChoices {
                agent: self.options.agent.clone(),
                mode: self.options.mode.clone(),
                importance: self.options.importance.clone(),
                permission_mode: self.options.permissions.clone(),
            },
        }]
    }

    /// The daemon did not take the message: it goes back into the input, unless the user
    /// is already writing the next one.
    pub(crate) fn chat_refused(&mut self, text: &str, why: String) -> Vec<Cmd> {
        self.chat.sending = false;
        if self.input.text().is_empty() {
            self.input.set(text);
        }
        self.notice = Some(why);
        Vec::new()
    }

    /// The daemon recorded what the user said: a new conversation is watched from now.
    pub(crate) fn chat_sent(&mut self, sent: ChatSent) -> Vec<Cmd> {
        self.chat.sending = false;
        let id = sent.conversation.id;
        let mut cmds = Vec::new();
        if self.chat.id != Some(id) {
            self.chat = Chat {
                id: Some(id),
                ..Chat::default()
            };
            cmds.push(Cmd::ChatWatch(id));
        }
        self.chat.about(&sent.conversation);
        self.chat.add(sent.message);
        self.chat.waiting = Some(Waiting {
            since: self.now,
            worked: false,
        });
        cmds
    }

    /// A watch began: the conversation's history.
    pub(crate) fn chat_history(&mut self, c: ChatWire) -> Vec<Cmd> {
        // Another conversation's history is stale: the user moved on meanwhile.
        if self.chat.id == Some(c.conversation.id) {
            self.chat.about(&c.conversation);
            if std::mem::take(&mut self.chat.restore) {
                self.restore_choices(c.conversation.choices);
            }
            for m in c.messages {
                self.chat.add(m);
            }
        }
        Vec::new()
    }

    /// A message said in a watched conversation.
    pub(crate) fn chat_message(&mut self, m: MessageWire) -> Vec<Cmd> {
        if m.role == "chef"
            && let Some(id) = &self.plan_told
            && m.tasks.contains(id)
        {
            // Chef answered the note: the plan, changed or not, opens again.
            self.dismissed_plans.remove(id);
            self.plan_told = None;
        }
        if self.chat.id != Some(m.conversation) {
            return Vec::new();
        }
        // Chef named or renamed it: the header follows at once.
        if m.name.is_some() {
            self.chat.name.clone_from(&m.name);
        }
        // Chef may say something and work on: then the wait ends with its turn.
        let works = self.chef.as_ref().is_some_and(|c| c.state == "thinking");
        if m.role == "chef" && !m.more && !works {
            self.chat.waiting = None;
        }
        let moved = m.moved_to.clone();
        self.chat.add(m);
        // Chef moved the work to another project (D-089): the screen follows it there,
        // to the conversation it continues in.
        let Some(to) = moved else {
            return Vec::new();
        };
        let mut cmds = self.move_to(std::path::Path::new(&to.folder));
        cmds.extend(self.switch_to(to.conversation));
        self.notice = Some(format!(
            "Chef moved the work to {}",
            crate::view::short_dir(&to.folder)
        ));
        cmds
    }

    /// Chef's state arrived: a turn that ended without an answer here ends the wait, and
    /// so does an answer that came while nobody saw Chef think (a reconnect, a short turn).
    pub(crate) fn chef_seen(&mut self, state: &str) {
        let answered = (self.chat.messages.last()).is_some_and(|m| m.role == "chef" && !m.more);
        let Some(wait) = &mut self.chat.waiting else {
            return;
        };
        match state {
            "thinking" => wait.worked = true,
            "idle" if wait.worked || answered => self.chat.waiting = None,
            _ => {}
        }
    }

    /// What Chef does now, for the status line: the daemon's word, which is some seconds
    /// old, or `thinking` from the moment the user's message is on its way.
    #[must_use]
    pub fn chef_state(&self) -> &str {
        let state = self.chef.as_ref().map_or("idle", |c| c.state.as_str());
        if state == "idle" && (self.chat.sending || self.chat.waiting.is_some()) {
            return "thinking";
        }
        state
    }

    /// What Chef does now, for the line under the conversation: its last tool call in a
    /// few words, else its state. While Chef waits for the user's yes, that is it.
    #[must_use]
    pub fn chef_doing(&self) -> &str {
        let asks = |a: &openchef_core::Approval| {
            a.conversation.is_some() && a.conversation == self.chat.id
        };
        if self.waiting_for_user().any(asks) {
            return "waits for your answer: /approvals";
        }
        let doing = self.chef.as_ref().and_then(|c| c.doing.as_deref());
        doing.unwrap_or_else(|| self.chef_state())
    }

    /// `pgup` (`up`) and `pgdn` in the conversation, by the page last drawn.
    pub(crate) fn scroll_chat(&mut self, up: bool) {
        let (last, page) = self.chat_scroll.get();
        self.chat.back = if up {
            (self.chat.back + page).min(last)
        } else {
            self.chat.back.min(last).saturating_sub(page)
        };
    }

    /// Back on the daemon: watches end with a connection, so the open one starts again.
    pub(crate) fn chat_connected(&mut self) -> Vec<Cmd> {
        match self.chat.id {
            Some(id) => vec![Cmd::ChatWatch(id)],
            None if self.chat.continue_last => {
                self.chat.continue_last = false;
                vec![Cmd::ChatList {
                    dir: self.cwd.clone(),
                    resume: false,
                }]
            }
            None => {
                // A list asked before the connection dropped never comes.
                self.earlier_asked = 0;
                self.ask_earlier()
            }
        }
    }

    /// The home screen's earlier conversations, asked for quietly.
    fn ask_earlier(&mut self) -> Vec<Cmd> {
        self.earlier_asked = self.earlier_asked.saturating_add(1);
        vec![Cmd::ChatList {
            dir: self.cwd.clone(),
            resume: true,
        }]
    }

    /// `/new`: the next message opens a new conversation.
    pub(crate) fn new_conversation(&mut self) -> Vec<Cmd> {
        let old = self.chat.id.take();
        self.chat = Chat::default();
        self.notice = Some("new conversation: say something to Chef".to_owned());
        let mut cmds: Vec<Cmd> = old.map(Cmd::ChatUnwatch).into_iter().collect();
        cmds.extend(self.ask_earlier());
        cmds
    }

    /// `/resume`: the folder's conversations to pick from arrive after the home
    /// screen's lists still on their way (found live: one of those opened the box).
    pub(crate) fn open_resume(&mut self) -> Vec<Cmd> {
        vec![Cmd::ChatList {
            dir: self.cwd.clone(),
            resume: true,
        }]
    }

    /// The folder's conversations: a picker for `/resume`, or the last one reopened
    /// (`--continue`).
    pub(crate) fn got_conversations(
        &mut self,
        list: Vec<ConversationWire>,
        resume: bool,
    ) -> Vec<Cmd> {
        if resume && self.earlier_asked > 0 {
            self.earlier_asked -= 1;
            self.earlier = list.into_iter().take(EARLIER).collect();
            return Vec::new();
        }
        if resume {
            if list.is_empty() {
                self.notice = Some("no earlier conversation in this folder".to_owned());
            } else {
                self.modal = Some(Modal::Resume { list, at: 0 });
            }
            return Vec::new();
        }
        if let Some(c) = list.into_iter().next() {
            return self.switch_to(c.id);
        }
        self.notice = Some("no earlier conversation here: a new one starts".to_owned());
        Vec::new()
    }

    /// Shows conversation `id`, its history arriving with the watch.
    pub(crate) fn switch_to(&mut self, id: i64) -> Vec<Cmd> {
        let mut cmds: Vec<Cmd> = self.chat.id.map(Cmd::ChatUnwatch).into_iter().collect();
        self.chat = Chat {
            id: Some(id),
            restore: true,
            ..Chat::default()
        };
        cmds.push(Cmd::ChatWatch(id));
        cmds
    }

    /// The choices kept with a reopened conversation become the input line's; one
    /// that kept none leaves what the user chose in this session.
    fn restore_choices(&mut self, c: openchef_api::ChatChoices) {
        if c != openchef_api::ChatChoices::default() {
            self.options.agent = c.agent;
            self.options.mode = c.mode;
            self.options.importance = c.importance;
            self.options.permissions = c.permission_mode;
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn resume_key(
        &mut self,
        k: KeyCode,
        list: Vec<ConversationWire>,
        at: usize,
    ) -> Vec<Cmd> {
        match k {
            KeyCode::Up => {
                self.modal = Some(Modal::Resume {
                    at: at.saturating_sub(1),
                    list,
                });
            }
            KeyCode::Down => {
                self.modal = Some(Modal::Resume {
                    at: (at + 1).min(list.len().saturating_sub(1)),
                    list,
                });
            }
            KeyCode::Enter => {
                if let Some(c) = list.get(at) {
                    return self.switch_to(c.id);
                }
            }
            _ => self.modal = Some(Modal::Resume { list, at }),
        }
        Vec::new()
    }
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

/// `/resume`'s picker: one conversation per line, the last spoken in first: its name
/// (or title), how long ago it was spoken in, and its folder when it is not `cwd`'s
/// (#422).
#[must_use]
pub fn resume_lines(
    list: &[ConversationWire],
    at: usize,
    now: Option<time::OffsetDateTime>,
    offset: time::UtcOffset,
    cwd: &str,
    width: usize,
) -> Vec<Line<'static>> {
    let mut out = vec![Line::raw("")];
    for (i, c) in list.iter().enumerate() {
        let when = ago(&c.updated_at, now).unwrap_or_else(|| local_minute(&c.updated_at, offset));
        let elsewhere = !std::path::Path::new(cwd).starts_with(&c.folder);
        let folder = if elsewhere {
            format!("  {}", c.folder)
        } else {
            String::new()
        };
        // The name gives way, so a narrow box still says when and where (#704).
        let room = width
            .saturating_sub(3 + 2 + when.chars().count().max(11) + folder.chars().count())
            .clamp(10, 50);
        let label = crate::transcript::first_line(c.name.as_deref().unwrap_or(&c.title), room);
        let (mark, style) = if i == at {
            (
                Span::styled(" › ", Style::new().fg(crate::view::ACCENT)),
                Style::new()
                    .fg(crate::view::ACCENT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            (Span::raw("   "), Style::new())
        };
        out.push(Line::from(vec![
            mark,
            Span::styled(format!("{label:<room$}"), style),
            Span::styled(format!("  {when:<11}{folder}"), dim()),
        ]));
    }
    out.push(Line::raw(""));
    out.push(Line::styled("   ↑↓ choose · enter open · esc close", dim()));
    out
}

/// When a conversation was last spoken in, for a list.
pub(crate) fn when(
    rfc3339: &str,
    now: Option<time::OffsetDateTime>,
    offset: time::UtcOffset,
) -> String {
    ago(rfc3339, now).unwrap_or_else(|| local_minute(rfc3339, offset))
}

/// `just now`, `12m ago`, `2h ago`, `yesterday`, `4 days ago`; `None` without a clock
/// or for a time that does not parse.
fn ago(rfc3339: &str, now: Option<time::OffsetDateTime>) -> Option<String> {
    let then = time::OffsetDateTime::parse(rfc3339, &time::format_description::well_known::Rfc3339)
        .ok()?;
    let gone = now? - then;
    Some(
        match (gone.whole_minutes(), gone.whole_hours(), gone.whole_days()) {
            (m, _, _) if m < 1 => "just now".to_owned(),
            (m, 0, _) => format!("{m}m ago"),
            (_, h, 0) => format!("{h}h ago"),
            (_, _, 1) => "yesterday".to_owned(),
            (_, _, d) => format!("{d} days ago"),
        },
    )
}

/// An RFC 3339 time as `YYYY-MM-DD HH:MM` on the local clock, as the event lines show
/// times (#316); text that does not parse is shown as it came.
fn local_minute(rfc3339: &str, offset: time::UtcOffset) -> String {
    time::OffsetDateTime::parse(rfc3339, &time::format_description::well_known::Rfc3339)
        .ok()
        .and_then(|t| {
            t.to_offset(offset)
                .format(time::macros::format_description!(
                    "[year]-[month]-[day] [hour]:[minute]"
                ))
                .ok()
        })
        .unwrap_or_else(|| rfc3339.to_owned())
}

/// The conversation as lines `width` wide: `you  › …` and `chef › …`, wrapped under
/// their text; a Chef message about tasks names them.
#[must_use]
pub fn lines(chat: &Chat, width: usize) -> Vec<Line<'static>> {
    marked_lines(chat, width, &|_| None).0
}

/// What a clickable spot of [`marked_lines`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Copies the message at this index.
    Copy(usize),
    /// Sends the answer at this index of the last message's answers (#575).
    Answer(usize),
    /// Shows what this message's task at the second index changed (#601).
    Changes(usize, usize),
    /// Opens the page of that task's project (#603).
    Open(usize, usize),
    /// Asks Chef to take that change back.
    TakeBack(usize, usize),
}

/// A clickable spot of [`marked_lines`]: its line, column and width.
pub type Spot = (usize, u16, u16, Mark);

/// The columns of `chef › `.
const LABEL: usize = 7;

/// [`lines`] with a ` Copy` after each Chef message's last row and, under the last
/// message when it is Chef's, its answers as buttons; and where each of them is. The last
/// message about a task that is `done` offers its changes and to take them back; with
/// `Some(true)` its project also has a page to open.
#[must_use]
pub fn marked_lines(
    chat: &Chat,
    width: usize,
    done: &dyn Fn(&str) -> Option<bool>,
) -> (Vec<Line<'static>>, Vec<Spot>) {
    const COPY: &str = "Copy";
    let mut marks = Vec::new();
    let text_width = width.saturating_sub(LABEL + 1).max(10);
    let mut out = Vec::new();
    // What was finished last stands out; older work keeps its offers, quietly.
    let newest = (0..chat.messages.len())
        .rev()
        .find(|i| !offers(chat, *i, done).is_empty());
    for (index, m) in chat.messages.iter().enumerate() {
        let chef = m.role == "chef";
        if !out.is_empty() {
            out.push(Line::raw(""));
        }
        let (label, style) = if chef {
            (
                "chef › ",
                Style::new()
                    .fg(crate::view::ACCENT)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            ("you  › ", Style::new().add_modifier(Modifier::BOLD))
        };
        let rows = if chef {
            crate::markdown::rows(&m.text, text_width)
        } else {
            let plain = wrap(&m.text, text_width);
            plain.into_iter().map(|r| vec![Span::raw(r)]).collect()
        };
        for (i, row) in rows.into_iter().enumerate() {
            let head = if i == 0 {
                Span::styled(format!(" {label}"), style)
            } else {
                Span::raw(" ".repeat(LABEL + 1))
            };
            let mut spans = vec![head];
            spans.extend(row);
            out.push(Line::from(spans));
        }
        if chef {
            // A full last row leaves no room: it goes on the next one (#607).
            if out
                .last()
                .is_none_or(|l| l.width() + 2 + COPY.len() > width)
            {
                out.push(Line::raw(" ".repeat(LABEL - 1)));
            }
            if let Some(last) = out.last_mut() {
                let at = last.width() + 2;
                last.spans.push(Span::raw("  "));
                last.spans
                    .push(Span::styled(COPY, dim().add_modifier(Modifier::UNDERLINED)));
                marks.push((
                    out.len() - 1,
                    u16::try_from(at).unwrap_or(u16::MAX),
                    4,
                    Mark::Copy(index),
                ));
            }
        }
        if chef && !m.tasks.is_empty() {
            let offers = offers(chat, index, done);
            let style = (newest == Some(index)).then(quiet);
            task_rows((index, m), &offers, (width, style), &mut out, &mut marks);
        }
    }
    if let Some(last) = chat.messages.last().filter(|m| m.role == "chef") {
        let answers: Vec<(String, Mark)> = last
            .answers
            .iter()
            .enumerate()
            .map(|(i, a)| (a.clone(), Mark::Answer(i)))
            .collect();
        let row = Row {
            lead: None,
            at: LABEL + 1,
            width,
            style: Some(Style::new().fg(Color::Black).bg(crate::view::ACCENT)),
        };
        buttons(&answers, row, &mut out, &mut marks);
    }
    if chat.sending {
        out.push(Line::styled(" sending…", dim()));
    }
    (out, marks)
}

/// The tasks of the message at `index` that offer something: finished, and named by no
/// later message of Chef's; `true` with a page to open.
fn offers(chat: &Chat, index: usize, done: &dyn Fn(&str) -> Option<bool>) -> Vec<(usize, bool)> {
    let chefs = |m: &MessageWire| m.role == "chef";
    let Some(m) = chat.messages.get(index).filter(|m| chefs(m)) else {
        return Vec::new();
    };
    let later = |id: &String| {
        chat.messages[index + 1..]
            .iter()
            .any(|n| chefs(n) && n.tasks.contains(id))
    };
    m.tasks
        .iter()
        .enumerate()
        .filter(|(_, id)| !later(id))
        .filter_map(|(t, id)| done(id).map(|page| (t, page)))
        .collect()
}

/// Under Chef's message at `index`: the tasks it is about, each with an offer on a row of
/// its own with its buttons.
fn task_rows(
    (index, m): (usize, &MessageWire),
    offers: &[(usize, bool)],
    (width, style): (usize, Option<Style>),
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<Spot>,
) {
    let lead = |ids: &str| Span::styled(format!("{}↳ task {ids}", " ".repeat(LABEL + 1)), dim());
    let named: Vec<&str> = m
        .tasks
        .iter()
        .enumerate()
        .filter(|(t, _)| offers.iter().all(|(o, _)| o != t))
        .map(|(_, id)| id.as_str())
        .collect();
    if !named.is_empty() {
        out.push(Line::from(lead(&named.join(", "))));
    }
    for &(t, page) in offers {
        let mut labels = vec![
            ("Changes".to_owned(), Mark::Changes(index, t)),
            ("Undo".to_owned(), Mark::TakeBack(index, t)),
        ];
        if page {
            labels.insert(0, ("Open page".to_owned(), Mark::Open(index, t)));
        }
        let row = Row {
            lead: Some(lead(&m.tasks[t])),
            at: LABEL + 1,
            width,
            style,
        };
        buttons(&labels, row, out, marks);
    }
}

/// A button that does not call for attention.
pub(crate) fn quiet() -> Style {
    Style::new()
        .fg(Color::Indexed(252))
        .bg(crate::view::SURFACE_ON)
}

/// Where a row of buttons stands, after `lead` or from column `at`, and how they look;
/// without a style they are links: dim words with ` · ` between them.
struct Row {
    lead: Option<Span<'static>>,
    at: usize,
    width: usize,
    style: Option<Style>,
}

/// A row of buttons; one that does not fit in the width starts the next row (#589).
fn buttons(
    labels: &[(String, Mark)],
    row: Row,
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<Spot>,
) {
    if labels.is_empty() {
        return;
    }
    let Row {
        lead,
        at,
        width,
        style,
    } = row;
    let (pad, gap) = if style.is_some() {
        (" ", "  ")
    } else {
        ("", " · ")
    };
    let style = style.unwrap_or_else(dim);
    let indent = || vec![Span::raw(" ".repeat(at))];
    let mut col = at;
    let mut spans = lead.map_or_else(indent, |lead| {
        col = lead.width() + gap.chars().count();
        vec![lead, Span::styled(gap, dim())]
    });
    for (a, mark) in labels {
        // Columns, not characters: a click finds the button by where it is drawn.
        let text = crate::transcript::first_line(a, width.saturating_sub(at + 2));
        let label = format!("{pad}{text}{pad}");
        let wide = Span::raw(label.as_str()).width();
        if col > at && col + wide > width {
            out.push(Line::from(std::mem::replace(&mut spans, indent())));
            col = at;
        }
        spans.push(Span::styled(label, style));
        marks.push((
            out.len(),
            u16::try_from(col).unwrap_or(u16::MAX),
            u16::try_from(wide).unwrap_or(u16::MAX),
            *mark,
        ));
        spans.push(Span::styled(gap, dim()));
        col += wide + gap.chars().count();
    }
    spans.pop(); // the gap after the last one
    out.push(Line::from(spans));
}

/// How wide the mark of a list item is: `- ` or `1. `; 0 for other text.
fn hang(line: &str) -> usize {
    match line.trim_start().as_bytes() {
        [b'-', b' ', ..] => 2,
        [b'0'..=b'9', b'.' | b')', b' ', ..] => 3,
        _ => 0,
    }
}

/// `text` in rows of at most `width` columns, broken between words where it can
/// (a longer word is cut); its own line breaks are kept, and a list item's next rows
/// stand under its text.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = text
        .lines()
        .flat_map(|para| {
            let cells: Vec<Cell> = para.chars().map(|c| (c, Style::default())).collect();
            wrap_cells(&cells, width)
        })
        .map(|row| row.into_iter().map(|(c, _)| c).collect())
        .collect();
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// A character and how it looks.
pub(crate) type Cell = (char, Style);

/// The terminal columns `c` takes: two for emoji and CJK (#704).
pub(crate) fn cols(c: char) -> usize {
    let mut buf = [0; 4];
    ratatui::text::Span::raw(&*c.encode_utf8(&mut buf)).width()
}

/// The columns of `cells`.
fn cells_cols(cells: &[Cell]) -> usize {
    cells.iter().map(|(c, _)| cols(*c)).sum()
}

/// How many of `cells` fit in `width` columns, at least one so every cut moves on.
pub(crate) fn fitting(chars: impl Iterator<Item = char>, width: usize) -> usize {
    let mut used = 0;
    let mut n = 0;
    for c in chars {
        used += cols(c);
        if used > width && n > 0 {
            break;
        }
        n += 1;
    }
    n
}

/// One line of text in rows, as [`wrap`] breaks them, each character with its style.
pub(crate) fn wrap_cells(para: &[Cell], width: usize) -> Vec<Vec<Cell>> {
    let lead = para.iter().take_while(|(c, _)| c.is_whitespace()).count();
    let para = &para[lead..];
    let start: String = para.iter().take(3).map(|(c, _)| c).collect();
    let hang = hang(&start);
    let width = width.saturating_sub(hang).max(1);
    let (mark, text) = para.split_at(hang.min(para.len()));
    let mut rows: Vec<Vec<Cell>> = Vec::new();
    let mut row: Vec<Cell> = Vec::new();
    for mut word in text
        .split(|(c, _)| c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        while cells_cols(word) > width {
            if !row.is_empty() {
                rows.push(std::mem::take(&mut row));
            }
            let (cut, rest) = word.split_at(fitting(word.iter().map(|(c, _)| *c), width));
            rows.push(cut.to_vec());
            word = rest;
        }
        if word.is_empty() {
            continue;
        }
        if !row.is_empty() && cells_cols(&row) + 1 + cells_cols(word) > width {
            rows.push(std::mem::take(&mut row));
        }
        if let Some((_, before)) = row.last().copied() {
            // Between two words of one style the space has it too.
            let style = if before == word[0].1 {
                before
            } else {
                Style::default()
            };
            row.push((' ', style));
        }
        row.extend_from_slice(word);
    }
    // A wide word cut to its end leaves no row behind it.
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    if hang > 0 {
        for (i, r) in rows.iter_mut().enumerate() {
            let blank = vec![(' ', Style::default()); hang];
            r.splice(..0, if i == 0 { mark.to_vec() } else { blank });
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use openchef_api::MessageWire;

    use super::{Chat, Mark, local_minute, marked_lines, wrap};

    #[test]
    fn resume_times_are_local() {
        let tr = time::UtcOffset::from_hms(3, 0, 0).unwrap();
        assert_eq!(
            local_minute("2026-12-09T18:18:05.123Z", tr),
            "2026-12-09 21:18"
        );
        assert_eq!(local_minute("not a time", tr), "not a time");
    }

    /// #704: emoji and CJK take two columns; a row never holds more columns than fit.
    #[test]
    fn wide_characters_wrap_by_their_columns() {
        assert_eq!(
            wrap("日本語日本語日本語", 6),
            ["日本語", "日本語", "日本語"]
        );
        assert_eq!(wrap("ok 🎉🎉 done", 6), ["ok", "🎉🎉", "done"]);
        assert_eq!(wrap("a 🎉 b", 4), ["a 🎉", "b"]);
        assert_eq!(
            wrap("日本語", 1),
            ["日", "本", "語"],
            "a character wider than the row"
        );
    }

    #[test]
    fn text_wraps_between_words() {
        assert_eq!(wrap("add a dark mode", 9), ["add a", "dark mode"]);
        assert_eq!(wrap("abcdefghij x", 4), ["abcd", "efgh", "ij x"]);
        assert_eq!(wrap("one\n\ntwo", 10), ["one", "", "two"]);
        let list = "- fişe tarih ekle\n2. bir iki üç";
        let rows = ["- fişe", "  tarih", "  ekle", "2. bir", "   iki", "   üç"];
        assert_eq!(wrap(list, 8), rows);
    }

    fn msg(id: i64, role: &str) -> MessageWire {
        MessageWire {
            id,
            conversation: 1,
            role: role.into(),
            text: format!("m{id}"),
            tasks: Vec::new(),
            answers: Vec::new(),
            at: String::new(),
            name: None,
            moved_to: None,
            more: false,
        }
    }

    /// Only what was finished last has buttons; older work has links, and each task of a
    /// message its own row. A click knows where every one of them is.
    #[test]
    fn older_offers_are_links_and_the_newest_are_buttons() {
        let about = |id, tasks: &[&str]| MessageWire {
            tasks: tasks.iter().map(|t| (*t).to_owned()).collect(),
            ..msg(id, "chef")
        };
        let mut c = Chat::default();
        c.add(about(1, &["old"]));
        c.add(about(2, &["busy", "a", "b"]));
        let done = |id: &str| (id != "busy").then_some(id == "old");
        let (lines, spots) = marked_lines(&c, 60, &done);
        let text: Vec<String> = lines.iter().map(ToString::to_string).collect();
        let rows: Vec<&str> = text
            .iter()
            .map(|l| l.trim())
            .filter(|l| l.starts_with('↳'))
            .collect();
        assert_eq!(
            rows,
            [
                "↳ task old · Open page · Changes · Undo",
                "↳ task busy",
                "↳ task a   Changes    Undo",
                "↳ task b   Changes    Undo",
            ]
        );
        for (line, column, wide, mark) in spots {
            let shown: String = text[line]
                .chars()
                .skip(column.into())
                .take(wide.into())
                .collect();
            let want = match mark {
                Mark::Copy(_) => "Copy",
                Mark::Open(..) => "Open page",
                Mark::Changes(..) => "Changes",
                Mark::TakeBack(..) => "Undo",
                Mark::Answer(_) => unreachable!("no answers here"),
            };
            assert_eq!(shown.trim(), want);
        }
    }

    #[test]
    fn messages_stay_in_order_and_once() {
        let mut c = Chat::default();
        c.add(msg(2, "chef"));
        c.add(msg(1, "user"));
        c.add(msg(2, "chef"));
        let ids: Vec<i64> = c.messages.iter().map(|m| m.id).collect();
        assert_eq!(ids, [1, 2]);
    }
}
