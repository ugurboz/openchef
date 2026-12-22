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
        if m.role == "chef" {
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

    /// Chef's state arrived: a turn that ended without an answer here ends the wait.
    pub(crate) fn chef_seen(&mut self, state: &str) {
        let Some(wait) = &mut self.chat.waiting else {
            return;
        };
        match state {
            "thinking" => wait.worked = true,
            "idle" if wait.worked => self.chat.waiting = None,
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
) -> Vec<Line<'static>> {
    let mut out = vec![Line::raw("")];
    for (i, c) in list.iter().enumerate() {
        let when = ago(&c.updated_at, now).unwrap_or_else(|| local_minute(&c.updated_at, offset));
        let label = crate::transcript::first_line(c.name.as_deref().unwrap_or(&c.title), 50);
        let elsewhere = !std::path::Path::new(cwd).starts_with(&c.folder);
        let folder = if elsewhere {
            format!("  {}", c.folder)
        } else {
            String::new()
        };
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
            Span::styled(format!("{label:<50}"), style),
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
    const LABEL: usize = 7;
    const COPY: &str = "Copy";
    let mut marks = Vec::new();
    let text_width = width.saturating_sub(LABEL + 1).max(10);
    let mut out = Vec::new();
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
        let rows = wrap(&m.text, text_width);
        for (i, row) in rows.into_iter().enumerate() {
            let head = if i == 0 {
                Span::styled(format!(" {label}"), style)
            } else {
                Span::raw(" ".repeat(LABEL + 1))
            };
            out.push(Line::from(vec![head, Span::raw(row)]));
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
            out.push(Line::styled(
                format!("{}↳ task {}", " ".repeat(LABEL + 1), m.tasks.join(", ")),
                dim(),
            ));
            for (t, id) in m.tasks.iter().enumerate() {
                let later = chat.messages[index + 1..]
                    .iter()
                    .any(|n| n.role == "chef" && n.tasks.contains(id));
                if let Some(page) = done(id).filter(|_| !later) {
                    // With several tasks each row names its own.
                    let of = if m.tasks.len() > 1 {
                        format!(" {id}")
                    } else {
                        String::new()
                    };
                    let mut labels = vec![
                        (format!("See the changes{of}"), Mark::Changes(index, t)),
                        ("Take it back".to_owned(), Mark::TakeBack(index, t)),
                    ];
                    if page {
                        labels.insert(0, ("Open the page".to_owned(), Mark::Open(index, t)));
                    }
                    buttons(&labels, LABEL + 1, width, &mut out, &mut marks);
                }
            }
        }
    }
    if let Some(last) = chat.messages.last().filter(|m| m.role == "chef") {
        let answers: Vec<(String, Mark)> = last
            .answers
            .iter()
            .enumerate()
            .map(|(i, a)| (a.clone(), Mark::Answer(i)))
            .collect();
        buttons(&answers, LABEL + 1, width, &mut out, &mut marks);
    }
    if chat.sending {
        out.push(Line::styled(" sending…", dim()));
    }
    (out, marks)
}

/// A row of buttons from column `at`; one that does not fit in `width` starts the next
/// row (#589). Chef's answers stand out; what can be done with a task is quieter.
fn buttons(
    labels: &[(String, Mark)],
    at: usize,
    width: usize,
    out: &mut Vec<Line<'static>>,
    marks: &mut Vec<Spot>,
) {
    if labels.is_empty() {
        return;
    }
    let mut spans = vec![Span::raw(" ".repeat(at))];
    let mut col = at;
    for (a, mark) in labels {
        let label = format!(
            " {} ",
            crate::transcript::first_line(a, width.saturating_sub(at + 2))
        );
        let wide = label.chars().count();
        if col > at && col + wide > width {
            out.push(Line::from(std::mem::replace(
                &mut spans,
                vec![Span::raw(" ".repeat(at))],
            )));
            col = at;
        }
        let style = match mark {
            Mark::Answer(_) => Style::new().fg(Color::Black).bg(crate::view::ACCENT),
            Mark::Changes(..) | Mark::Open(..) | Mark::TakeBack(..) | Mark::Copy(_) => {
                Style::new().add_modifier(Modifier::REVERSED)
            }
        };
        spans.push(Span::styled(label, style));
        marks.push((
            out.len(),
            u16::try_from(col).unwrap_or(u16::MAX),
            u16::try_from(wide).unwrap_or(u16::MAX),
            *mark,
        ));
        spans.push(Span::raw("  "));
        col += wide + 2;
    }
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

/// `text` in rows of at most `width` characters, broken between words where it can
/// (a longer word is cut); its own line breaks are kept, and a list item's next rows
/// stand under its text.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for para in text.lines() {
        let hang = hang(para);
        let width = width.saturating_sub(hang).max(1);
        let first = rows.len();
        let mut row = String::new();
        for word in para
            .trim_start()
            .get(hang..)
            .unwrap_or("")
            .split_whitespace()
        {
            let mut word: Vec<char> = word.chars().collect();
            while word.len() > width {
                if !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
                rows.push(word.drain(..width).collect());
            }
            let word: String = word.into_iter().collect();
            let len = row.chars().count();
            if len > 0 && len + 1 + word.chars().count() > width {
                rows.push(std::mem::take(&mut row));
            }
            if !row.is_empty() {
                row.push(' ');
            }
            row.push_str(&word);
        }
        rows.push(row);
        if hang > 0 {
            let mark = &para.trim_start()[..hang];
            for (i, r) in rows[first..].iter_mut().enumerate() {
                let head = if i == 0 { mark } else { "   " };
                *r = format!("{head:<hang$.hang$}{r}");
            }
        }
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

#[cfg(test)]
mod tests {
    use openchef_api::MessageWire;

    use super::{Chat, local_minute, wrap};

    #[test]
    fn resume_times_are_local() {
        let tr = time::UtcOffset::from_hms(3, 0, 0).unwrap();
        assert_eq!(
            local_minute("2026-12-09T18:18:05.123Z", tr),
            "2026-12-09 21:18"
        );
        assert_eq!(local_minute("not a time", tr), "not a time");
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
