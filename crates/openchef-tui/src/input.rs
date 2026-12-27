//! The input line (R6.2): a one-line editor with history, and the slash commands it
//! understands (§12.2). Plain text starts a pipeline, as `openchef "<request>"` does.

/// A one-line editor: text, a cursor (in characters) and the submitted history.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Line {
    text: String,
    cursor: usize,
    history: Vec<String>,
    /// The history entry shown, counted from the newest.
    recall: Option<usize>,
}

/// The most history entries kept.
pub const HISTORY: usize = 200;

impl Line {
    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The cursor, in characters from the start.
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// Starts with earlier sessions' entries, oldest first; the newest [`HISTORY`] stay.
    pub fn load_history(&mut self, entries: Vec<String>) {
        let over = entries.len().saturating_sub(HISTORY);
        self.history = entries.into_iter().skip(over).collect();
        self.recall = None;
    }

    /// Replaces the text and puts the cursor at its end.
    pub fn set(&mut self, text: &str) {
        text.clone_into(&mut self.text);
        self.cursor = self.text.chars().count();
        self.recall = None;
    }

    /// The text in rows at most `width` columns wide, and the cursor's row and column. A
    /// full row breaks after its last space, or inside a word as wide as the row; no
    /// character is dropped, so the cursor is always on its own character; a line break
    /// is its row's last character.
    #[must_use]
    pub fn rows(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let columns = |s: &str| ratatui::text::Span::raw(s).width();
        // The last column stays free for the cursor; a wide character needs two.
        let room = width.max(3) - 1;
        let mut rows = vec![String::new()];
        for c in self.text.chars() {
            let Some(row) = rows.last_mut() else { break };
            row.push(c);
            if c == '\n' {
                rows.push(String::new());
            } else if columns(row) > room {
                let last = row.len() - c.len_utf8();
                let cut = row[..last].rfind(' ').map_or(last, |at| at + 1);
                let rest = row.split_off(cut);
                rows.push(rest);
            }
        }
        let mut left = self.cursor;
        let end = rows.len() - 1;
        for (i, row) in rows.iter().enumerate() {
            let chars = row.chars().count();
            if left < chars || i == end {
                let before: String = row.chars().take(left).collect();
                return (rows.clone(), (i, columns(&before)));
            }
            left -= chars;
        }
        (rows, (0, 0))
    }

    fn byte(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }

    /// Inserts `c` at the cursor.
    pub fn insert(&mut self, c: char) {
        let at = self.byte(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// Inserts `s` at the cursor in one piece: a paste inserted a character at a time
    /// takes time that grows with the square of its length (#206).
    pub fn insert_str(&mut self, s: &str) {
        let at = self.byte(self.cursor);
        self.text.insert_str(at, s);
        self.cursor += s.chars().count();
    }

    /// Deletes the character before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let at = self.byte(self.cursor - 1);
        self.text.remove(at);
        self.cursor -= 1;
    }

    /// Deletes the character under the cursor.
    pub fn delete(&mut self) {
        if self.cursor < self.text.chars().count() {
            let at = self.byte(self.cursor);
            self.text.remove(at);
        }
    }

    /// Moves the cursor by `by` characters, within the text.
    pub fn step(&mut self, by: isize) {
        let len = self.text.chars().count();
        self.cursor = self.cursor.saturating_add_signed(by).min(len);
    }

    /// Moves the cursor to the start (`false`) or the end (`true`).
    pub fn edge(&mut self, end: bool) {
        self.cursor = if end { self.text.chars().count() } else { 0 };
    }

    /// Shows an older (`true`) or newer history entry; past the newest, an empty line.
    pub fn recall(&mut self, older: bool) {
        if self.history.is_empty() {
            return;
        }
        let next = match (self.recall, older) {
            (None, true) => Some(0),
            (Some(n), true) => Some((n + 1).min(self.history.len() - 1)),
            (None | Some(0), false) => None,
            (Some(n), false) => Some(n - 1),
        };
        self.recall = next;
        self.text = next.map_or_else(String::new, |n| {
            self.history[self.history.len() - 1 - n].clone()
        });
        self.cursor = self.text.chars().count();
    }

    /// Takes the text for submission, remembering it; `None` when it is blank.
    pub fn submit(&mut self) -> Option<String> {
        let text = std::mem::take(&mut self.text).trim().to_owned();
        self.cursor = 0;
        self.recall = None;
        if text.is_empty() {
            return None;
        }
        if self.history.last() != Some(&text) {
            self.history.push(text.clone());
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
        Some(text)
    }
}

/// What a submitted line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Say something to Chef (plain text, R7.O4).
    Say(String),
    /// `/agent <name>` pins an agent; `/agent auto` routes again.
    Agent(Option<String>),
    /// `/mode isolated|team`.
    Mode(String),
    /// `/importance low|normal|high|critical`.
    Importance(String),
    /// `/permissions <mode>`.
    Permissions(String),
    /// `/quota`: each pool's health and resets.
    Quota,
    /// `/clis`: the agent CLIs OpenChef can use.
    Clis,
    /// `/help`.
    Help,
    /// `/cancel`: the opened task.
    Cancel,
    /// `/retry`: the opened task.
    Retry,
    /// `/merge`: the opened task's branch into the user's branch.
    Merge,
    /// `/report`: what the opened task did (§21.4), in the task pane; again goes back.
    Report,
    /// `/diff [task]`: what a task changed (#601); without one, the opened task or the
    /// last one that finished in the conversation.
    Diff(Option<String>),
    /// `/quit`.
    Quit,
    /// `/layout grid|tabs|list`.
    Layout(openchef_config::Layout),
    /// `/side`: shows or hides the right column, as `ctrl+b` does.
    Side,
    /// `/view`: the running agents' live board.
    View,
    /// `/events`: notable events of every task, as `ctrl+e` does.
    Events,
    /// `/debate`: the opened task's debate or its events, as `ctrl+o` does.
    Debate,
    /// `/model`.
    Model,
    /// `/new`: a new conversation with Chef (R7.O4).
    New,
    /// `/resume`: an earlier conversation of this folder (R7.O4).
    Resume,
    /// `/settings`: the office's values in `config.toml` (R7.O6).
    Settings,
    /// `/memory`: what Chef learned, and its switch (#334).
    Memory,
    /// `/sandbox`: normal or sandbox mode for new tasks, with a confirmation (D-067).
    Sandbox,
    /// `/quick`: the often-changed settings in one panel, as `ctrl+s` (#383).
    Quick,
    /// `/mode`, `/permissions` or `/importance` without a value: the panel on that row.
    QuickAt(&'static str),
    /// `/away [on|off|nosandbox]`: the away switch (D-079); on starts new tasks sandboxed
    /// unless `nosandbox`.
    Away {
        /// Away or back.
        on: bool,
        /// New tasks start in the sandbox while away.
        sandbox: bool,
    },
    /// `/decisions`: Chef's decisions on the opened task (R7.C4).
    Decisions,
    /// `/approvals`: the requests waiting for the user.
    Approvals,
    /// `/plan`: the plan waiting for approval.
    Plan,
    /// `/cd <path>`: the folder new tasks run in.
    Cd(String),
    /// `/chef`: Chef's state (D-046); Chef cannot be switched off (D-062).
    Chef,
    /// `/chef codex`: the CLI Chef runs on from its next turn; `/chef auto` leaves it to
    /// the router.
    ChefOn(Option<String>),
    /// `/start`: starts the daemon when it is not running (#606).
    Start,
}

/// How `/council <topic>` reaches Chef (D-101); Chef's role names it.
pub const COUNCIL: &str = "Council this: ";

/// Every slash command with its argument and what it does, for `/help` and completion.
pub const COMMANDS: &[(&str, &str, &str)] = &[
    ("/new", "", "a new conversation with Chef"),
    ("/resume", "", "an earlier conversation of this folder"),
    (
        "/agent",
        "<name>|auto",
        "pin an agent for new tasks, or route again",
    ),
    (
        "/mode",
        "[isolated|team]",
        "workspace mode of new pipelines",
    ),
    (
        "/council",
        "<what to plan>",
        "every CLI plans it, they rank the plans, Chef picks",
    ),
    (
        "/importance",
        "[low|normal|high|critical]",
        "debate depth of new tasks",
    ),
    (
        "/permissions",
        "[manual|acceptEdits|plan|auto|dontAsk|bypassPermissions]",
        "permission mode of new tasks",
    ),
    ("/quota", "", "each pool's health and resets"),
    (
        "/clis",
        "",
        "the agent CLIs: signed in, ready, or what is missing",
    ),
    (
        "/layout",
        "grid|tabs|list",
        "how the running agents are arranged",
    ),
    ("/view", "", "what each agent does right now, live (↓)"),
    ("/side", "", "show or hide the right column (ctrl+b)"),
    ("/events", "", "notable events of every task (ctrl+e)"),
    (
        "/debate",
        "",
        "the opened task's debate, or its events (ctrl+o)",
    ),
    ("/model", "", "model and effort per profile and CLI"),
    ("/settings", "", "session limits and how Chef works"),
    ("/memory", "", "what Chef learned; on or off, forget"),
    ("/sandbox", "", "switch between normal and sandbox mode"),
    (
        "/quick",
        "",
        "away, sandbox, Chef, agent, permissions, mode, importance, profile (ctrl+s)",
    ),
    (
        "/away",
        "[off|nosandbox]",
        "away: nothing asks you, Chef decides; tasks run in the sandbox",
    ),
    ("/approvals", "", "the requests waiting for you"),
    ("/plan", "", "the plan waiting for approval"),
    ("/cd", "<path>", "the folder new tasks run in"),
    (
        "/chef",
        "[cli|auto]",
        "Chef, the lead: its state, or the CLI it runs on",
    ),
    (
        "/start",
        "",
        "start the OpenChef service when it is not running",
    ),
    ("/cancel", "", "cancel the opened task"),
    ("/retry", "", "retry the opened task"),
    ("/merge", "", "bring the opened task into your branch"),
    ("/diff", "[task]", "what a task changed"),
    (
        "/report",
        "",
        "what the opened task did, or back to its events",
    ),
    (
        "/decisions",
        "",
        "Chef's decisions on the opened task, or its events",
    ),
    ("/help", "", "this list"),
    ("/quit", "", "leave (tasks keep running)"),
];

const MODES: [&str; 2] = ["isolated", "team"];
const IMPORTANCE: [&str; 4] = ["low", "normal", "high", "critical"];
const PERMISSIONS: [&str; 6] = [
    "manual",
    "acceptEdits",
    "plan",
    "auto",
    "dontAsk",
    "bypassPermissions",
];

/// The commands whose name starts with what was typed (`/`, `/im`), for the hint.
#[must_use]
pub fn completions(typed: &str) -> Vec<&'static (&'static str, &'static str, &'static str)> {
    if !typed.starts_with('/') || typed.contains(' ') {
        return Vec::new();
    }
    COMMANDS
        .iter()
        .filter(|(n, _, _)| n.starts_with(typed))
        .collect()
}

fn one_of(value: &str, allowed: &[&str], what: &str) -> Result<String, String> {
    if allowed.contains(&value) {
        Ok(value.to_owned())
    } else {
        Err(format!("{what} must be one of {}", allowed.join(", ")))
    }
}

/// Reads a submitted line.
///
/// # Errors
///
/// What is wrong with it, for the user.
pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let Some(rest) = line.strip_prefix('/') else {
        return Ok(Command::Say(line.to_owned()));
    };
    let (name, arg) = rest
        .split_once(char::is_whitespace)
        .map_or((rest, ""), |(n, a)| (n, a.trim()));
    // No command has a `/` in its name: `/Users/me/shop` is a path for Chef (#461).
    if name.contains('/') {
        return Ok(Command::Say(line.to_owned()));
    }
    let need = |what: &str| -> Result<(), String> {
        if arg.is_empty() {
            Err(format!("/{name} needs {what}"))
        } else {
            Ok(())
        }
    };
    match name {
        "agent" => need("an agent name or auto")
            .map(|()| Command::Agent((arg != "auto").then(|| arg.to_owned()))),
        // Without a value the panel opens on its row, to choose from (2026-12-18).
        "mode" if arg.is_empty() => Ok(Command::QuickAt("Mode")),
        "importance" if arg.is_empty() => Ok(Command::QuickAt("Importance")),
        "permissions" if arg.is_empty() => Ok(Command::QuickAt("Permissions")),
        "mode" => one_of(arg, &MODES, "/mode").map(Command::Mode),
        // D-101: a message Chef reads as a request for a council.
        "council" => need("what to plan").map(|()| Command::Say(format!("{COUNCIL}{arg}"))),
        "importance" => one_of(arg, &IMPORTANCE, "/importance").map(Command::Importance),
        "permissions" => one_of(arg, &PERMISSIONS, "/permissions").map(Command::Permissions),
        "quota" => Ok(Command::Quota),
        "clis" => Ok(Command::Clis),
        "model" | "models" => Ok(Command::Model),
        "new" => Ok(Command::New),
        "resume" => Ok(Command::Resume),
        "settings" => Ok(Command::Settings),
        "memory" => Ok(Command::Memory),
        "sandbox" => Ok(Command::Sandbox),
        "quick" => Ok(Command::Quick),
        "away" => match arg {
            "" | "on" => Ok(Command::Away {
                on: true,
                sandbox: true,
            }),
            "nosandbox" => Ok(Command::Away {
                on: true,
                sandbox: false,
            }),
            "off" => Ok(Command::Away {
                on: false,
                sandbox: false,
            }),
            _ => Err("/away takes on, off or nosandbox".to_owned()),
        },
        "decisions" => Ok(Command::Decisions),
        "side" => Ok(Command::Side),
        "view" => Ok(Command::View),
        "events" => Ok(Command::Events),
        "debate" => Ok(Command::Debate),
        "approvals" => Ok(Command::Approvals),
        "plan" => Ok(Command::Plan),
        "layout" => arg.parse().map(Command::Layout).map_err(|_| {
            let all: Vec<&str> = openchef_config::Layout::ALL
                .iter()
                .map(|l| l.as_str())
                .collect();
            format!("/layout must be one of {}", all.join(", "))
        }),
        "help" => Ok(Command::Help),
        "cancel" => Ok(Command::Cancel),
        "retry" => Ok(Command::Retry),
        "merge" => Ok(Command::Merge),
        "report" => Ok(Command::Report),
        "diff" => Ok(Command::Diff((!arg.is_empty()).then(|| arg.to_owned()))),
        "cd" => need("a folder").map(|()| Command::Cd(arg.to_owned())),
        "chef" if arg.is_empty() => Ok(Command::Chef),
        "chef" if arg == "off" => Err("Chef cannot be switched off".to_owned()),
        "chef" => Ok(Command::ChefOn((arg != "auto").then(|| arg.to_owned()))),
        "start" => Ok(Command::Start),
        "quit" | "exit" => Ok(Command::Quit),
        other => Err(format!("unknown command /{other}; /help lists them")),
    }
}

#[cfg(test)]
mod tests {
    use super::{Command, Line, completions, parse};

    #[test]
    fn editing_moves_by_characters() {
        let mut l = Line::default();
        for c in "aşb".chars() {
            l.insert(c);
        }
        l.step(-1);
        l.backspace();
        assert_eq!((l.text(), l.cursor()), ("ab", 1));
        l.insert('ç');
        l.edge(false);
        l.delete();
        assert_eq!(l.text(), "çb");
        l.step(10);
        assert_eq!(l.cursor(), 2);
    }

    /// Nothing typed is dropped, and the cursor stays on its character: at the end, at a
    /// break, and after characters two columns wide.
    #[test]
    fn rows_keep_every_character_and_the_cursor() {
        let mut l = Line::default();
        l.set("add a dark mode");
        let (rows, at) = l.rows(8);
        assert_eq!(rows, ["add a ", "dark ", "mode"]);
        assert_eq!(at, (2, 4));
        l.edge(false);
        assert_eq!(l.rows(8).1, (0, 0));
        l.step(6);
        assert_eq!(l.rows(8).1, (1, 0), "the first of the second row");
        l.set("日本語日本語");
        let (rows, at) = l.rows(7);
        assert_eq!((rows.concat(), at), (l.text().to_owned(), (1, 6)));
        l.set("ab\n\nc");
        assert_eq!(l.rows(8).0, ["ab\n", "\n", "c"]);
        l.step(-1);
        assert_eq!(l.rows(8).1, (2, 0));
        l.step(-2);
        assert_eq!(l.rows(8).1, (0, 2), "before the break");
        assert_eq!(Line::default().rows(0), (vec![String::new()], (0, 0)));
    }

    /// #206: a paste goes in as one piece at the cursor, counted in characters.
    #[test]
    fn a_pasted_text_is_inserted_at_once() {
        let mut l = Line::default();
        l.set("ağ");
        l.step(-1);
        l.insert_str("çöx");
        assert_eq!((l.text(), l.cursor()), ("açöxğ", 4));
        // Large enough that inserting it a character at a time would take minutes.
        let big = "ş".repeat(1 << 20);
        l.insert_str(&big);
        assert_eq!(l.cursor(), 4 + (1 << 20));
        assert!(l.text().starts_with("açöxş") && l.text().ends_with("şğ"));
    }

    #[test]
    fn history_recalls_and_returns_to_an_empty_line() {
        let mut l = Line::default();
        for t in ["one", "two", "two", "  "] {
            l.set(t);
            let _submitted = l.submit();
        }
        l.recall(true);
        assert_eq!(l.text(), "two");
        l.recall(true);
        l.recall(true);
        assert_eq!(l.text(), "one", "stops at the oldest; duplicates kept once");
        l.recall(false);
        l.recall(false);
        assert_eq!(l.text(), "");
    }

    #[test]
    fn commands_are_parsed_and_checked() {
        assert_eq!(
            parse(" add rate limiting "),
            Ok(Command::Say("add rate limiting".into()))
        );
        assert_eq!(parse("/agent auto"), Ok(Command::Agent(None)));
        assert_eq!(
            parse("/agent opus"),
            Ok(Command::Agent(Some("opus".into())))
        );
        assert_eq!(parse("/mode team"), Ok(Command::Mode("team".into())));
        assert_eq!(
            parse("/council add sign-in"),
            Ok(Command::Say("Council this: add sign-in".into()))
        );
        assert!(parse("/council").is_err());
        assert_eq!(
            parse("/permissions acceptEdits"),
            Ok(Command::Permissions("acceptEdits".into()))
        );
        assert!(parse("/mode solo").unwrap_err().contains("isolated, team"));
        assert!(
            parse("/run x").unwrap_err().contains("/help"),
            "D-080: no /run"
        );
        assert!(parse("/nope").unwrap_err().contains("/help"));
        // #461: a path is a message to Chef, not an unknown command.
        assert_eq!(
            parse("/Users/me/shop is the project"),
            Ok(Command::Say("/Users/me/shop is the project".into()))
        );
        assert_eq!(parse("/exit"), Ok(Command::Quit));
        assert_eq!(parse("/report"), Ok(Command::Report));
        let names: Vec<&str> = completions("/m").iter().map(|c| c.0).collect();
        assert_eq!(names, ["/mode", "/model", "/memory", "/merge"]);
        assert_eq!(completions("/mode t"), Vec::<&(&str, &str, &str)>::new());
    }
}
