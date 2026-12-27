//! What the input line does (R6.2): editing keys, and a submitted line turned into a
//! daemon call or a change of options.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::QuotaResult;

use crate::app::{App, Cmd, Focus, Link, Popup};
use crate::input::{self, COMMANDS, Command, parse};

/// The title of `/quota`'s box: a fresh reading replaces only that box.
pub(crate) const QUOTA: &str = "quota";

impl App {
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn input_key(&mut self, k: KeyEvent) -> Vec<Cmd> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let menu = self.menu();
        match k.code {
            KeyCode::Esc if !menu.is_empty() => self.completion_hidden = true,
            KeyCode::Esc if self.zoom => self.zoom = false,
            // As in the CLIs: esc stops Chef while it works on what the user said.
            KeyCode::Esc if self.chat.waiting.is_some() => return vec![Cmd::StopChef],
            // Terminals that tell them apart: a new line, as in Claude Code.
            KeyCode::Enter
                if k.modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.edited_with(|l| l.insert('\n'));
            }
            KeyCode::Enter if !menu.is_empty() => {
                let (name, arg, _) = *menu[self.completion.min(menu.len() - 1)];
                // An optional argument (`[…]`) runs the bare command, as a
                // missing one does; a required one is completed for typing.
                if arg.is_empty() || arg.starts_with('[') {
                    self.input.set(name);
                    return self.submit();
                }
                self.complete_to(name);
            }
            KeyCode::Enter => return self.submit(),
            KeyCode::Up if !menu.is_empty() => {
                self.completion = (self.completion + menu.len() - 1) % menu.len();
            }
            KeyCode::Down if !menu.is_empty() => {
                self.completion = (self.completion + 1) % menu.len();
            }
            KeyCode::Tab if !menu.is_empty() => {
                let (name, _, _) = *menu[self.completion.min(menu.len() - 1)];
                self.complete_to(name);
            }
            KeyCode::Tab if self.input.text().is_empty() => self.enter_board(),
            KeyCode::Char('u') if ctrl => self.edited_with(|l| l.set("")),
            KeyCode::Char('a') if ctrl => self.input.edge(false),
            KeyCode::Char('e') if ctrl => self.input.edge(true),
            KeyCode::Char('d') if ctrl => self.edited_with(input::Line::delete),
            KeyCode::Char(c) if !ctrl => self.edited_with(|l| l.insert(c)),
            KeyCode::Backspace => self.edited_with(input::Line::backspace),
            KeyCode::Delete => self.edited_with(input::Line::delete),
            KeyCode::Left => self.input.step(-1),
            KeyCode::Right => self.input.step(1),
            KeyCode::Home => self.input.edge(false),
            KeyCode::End => self.input.edge(true),
            KeyCode::PageUp => self.scroll_chat(true),
            KeyCode::PageDown => self.scroll_chat(false),
            KeyCode::Up => self.input.recall(true),
            // The status line's button (`↓ view`).
            KeyCode::Down if self.input.text().is_empty() && !self.agents().is_empty() => {
                self.open_view();
            }
            KeyCode::Down => self.input.recall(false),
            _ => {}
        }
        Vec::new()
    }

    /// A paste (R6.6): one line into a question's answer box when one is open, otherwise
    /// into the input with its line breaks. It never submits and never picks a choice.
    pub(crate) fn paste(&mut self, text: &str) -> Vec<Cmd> {
        let text = crate::keys::lines(text);
        if text.is_empty() || self.popup.is_some() {
            return Vec::new();
        }
        // A box whose answers are digits steps aside, as for a typed letter (D-047).
        if matches!(
            self.modal,
            Some(
                crate::app::Modal::Away { .. }
                    | crate::app::Modal::Sandbox { .. }
                    | crate::app::Modal::Menu { .. }
                    | crate::app::Modal::Projects { .. }
            )
        ) {
            self.dismiss_modal();
        } else if self.modal.is_some() {
            self.paste_answer(&crate::keys::one_line(&text));
            return Vec::new();
        }
        self.focus = Focus::Input;
        self.edited_with(|l| l.insert_str(&text));
        Vec::new()
    }

    /// The `/` popup's entries for what is typed; empty when hidden.
    #[must_use]
    pub fn menu(&self) -> Vec<&'static (&'static str, &'static str, &'static str)> {
        if self.completion_hidden {
            return Vec::new();
        }
        input::completions(self.input.text())
    }

    /// Changes the text: the popup starts over and boxes wait for a pause.
    fn edited_with(&mut self, change: impl FnOnce(&mut input::Line)) {
        change(&mut self.input);
        self.completion = 0;
        self.completion_hidden = false;
        self.last_typed = self.now;
    }

    /// Completes the popup's selection; a command that takes an argument gets a space.
    fn complete_to(&mut self, name: &str) {
        let takes_arg = COMMANDS
            .iter()
            .any(|(n, arg, _)| *n == name && !arg.is_empty());
        let text = if takes_arg {
            format!("{name} ")
        } else {
            name.to_owned()
        };
        self.edited_with(|l| l.set(&text));
    }

    pub(crate) fn submit(&mut self) -> Vec<Cmd> {
        let Some(line) = self.input.submit() else {
            return Vec::new();
        };
        self.completion = 0;
        self.completion_hidden = false;
        // An earlier line's notice is stale now (#247); this line sets its own.
        self.notice = None;
        let mut cmds = vec![Cmd::Remember(line.clone())];
        match parse(&line) {
            Ok(c) => cmds.extend(self.command(c)),
            Err(why) => self.notice = Some(why),
        }
        cmds
    }

    /// The chosen agent's task while the agents are in view, else the opened one; a
    /// notice when there is neither.
    fn target(&mut self, verb: &str) -> Option<String> {
        let chosen = || {
            let agents = self.agents();
            let a = agents.get(self.cell_index(agents.len()))?;
            self.board.then(|| a.task.task.id.clone())
        };
        let id = chosen().or_else(|| self.opened.as_ref().map(|o| o.id.clone()));
        if id.is_none() {
            self.notice = Some(format!("open a task to {verb} it"));
        }
        id
    }

    /// `/diff`: the named task, else the opened one, else the one whose "Changes"
    /// the conversation shows last.
    fn diff(&mut self, task: Option<String>) -> Vec<Cmd> {
        let reported = || {
            let done = |id: &&String| {
                let found = self.tasks.iter().find(|t| t.id == **id);
                found.is_some_and(|t| t.status == "done")
            };
            let said = self.chat.messages.iter().rev();
            said.flat_map(|m| m.tasks.iter()).find(done).cloned()
        };
        let chosen = self.opened.is_some() || self.board;
        let task = task.or_else(|| if chosen { None } else { reported() });
        let task = task.or_else(|| self.target("diff"));
        task.map(Cmd::Diff).into_iter().collect()
    }

    /// `/quota`: the last reading shows at once; a fresh one replaces it when it comes.
    pub(crate) fn show_quota(&mut self) -> Vec<Cmd> {
        self.popup = Some(self.quota.as_ref().map_or_else(
            || Popup {
                title: QUOTA.to_owned(),
                lines: vec!["reading…".to_owned()],
                diff: false,
                scroll: 0,
            },
            |q| quota_popup(q, self.now, self.local_offset),
        ));
        self.quota_popup = true;
        vec![Cmd::Quota]
    }

    pub(crate) fn command(&mut self, c: Command) -> Vec<Cmd> {
        // Every message goes to Chef at once; Chef moves to the project it names
        // (D-089).
        self.start(c)
    }

    /// New tasks run in `dir` from now on; its kind follows from the session, which
    /// runs git off the input loop (#105).
    pub(crate) fn move_to(&mut self, dir: &std::path::Path) -> Vec<Cmd> {
        self.cwd_kind = None;
        self.cwd_branch = None;
        self.cwd = dir.to_string_lossy().into_owned();
        self.notice = Some(format!("new tasks run in {}", self.cwd));
        let mut cmds = vec![Cmd::FolderKind(self.cwd.clone())];
        // The next connection asks for itself.
        if self.link == Link::Up {
            cmds.push(Cmd::WatchApprovals(self.cwd.clone()));
        }
        cmds
    }

    /// The user goes to `dir`. The open conversation belongs to its project: outside it
    /// a new one starts, and the old one stays under that project's earlier chats.
    pub(crate) fn change_folder(&mut self, dir: &std::path::Path) -> Vec<Cmd> {
        let mut cmds = self.move_to(dir);
        if self.chat.id.is_some() && !dir.starts_with(&self.chat.folder) {
            let said = self.notice.take();
            cmds.extend(self.new_conversation());
            self.notice = said;
        }
        cmds
    }

    fn start(&mut self, c: Command) -> Vec<Cmd> {
        let set = |what: &str, v: Option<&str>| {
            format!("{what} for new tasks: {}", v.unwrap_or("default"))
        };
        match c {
            Command::Chef => {
                self.chef_popup = true;
                return vec![Cmd::Chef];
            }
            Command::ChefOn(cli) => {
                // The daemon's refusal of an unknown CLI replaces it.
                self.notice = Some(cli.as_ref().map_or_else(
                    || "OpenChef chooses Chef's CLI from its next turn".to_owned(),
                    |c| format!("Chef runs on {c} from its next turn"),
                ));
                return vec![Cmd::SetChef(cli)];
            }
            Command::Cd(arg) => {
                match crate::folders::resolve(&arg, std::path::Path::new(&self.cwd)) {
                    Ok(dir) => return self.change_folder(&dir),
                    Err(why) => self.notice = Some(why),
                }
            }
            Command::Say(text) => return self.say(text),
            Command::Agent(Some(a))
                if !self.agent_names.is_empty() && !self.agent_names.contains(&a) =>
            {
                self.notice = Some(format!(
                    "/agent must be auto or one of: {}",
                    self.agent_names.join(", ")
                ));
            }
            Command::Agent(a) => {
                self.notice = Some(set("agent", a.as_deref().or(Some("routed"))));
                self.options.agent = a;
            }
            Command::Mode(m) => {
                self.notice = Some(set("mode", Some(&m)));
                self.options.mode = Some(m);
            }
            Command::Importance(i) => {
                self.notice = Some(set("importance", Some(&i)));
                self.options.importance = Some(i);
            }
            Command::Permissions(p) => {
                self.notice = Some(set("permissions", Some(&p)));
                self.options.permissions = Some(p);
            }
            Command::Quota => return self.show_quota(),
            Command::Clis => return self.open_clis(),
            Command::Layout(l) => self.set_layout(l),
            Command::Model => return self.open_models(),
            Command::New => return self.new_conversation(),
            Command::Resume => return self.open_resume(),
            Command::Settings => return self.open_settings(),
            Command::Memory => return self.open_memory(),
            Command::Sandbox => return self.open_sandbox(),
            Command::Quick => return self.open_quick(),
            Command::QuickAt("Mode") => return self.open_menu(crate::quick::Row::Mode),
            Command::QuickAt("Permissions") => {
                return self.open_menu(crate::quick::Row::Permissions);
            }
            Command::QuickAt(label) => return self.open_quick_at(label),
            Command::Away { on, sandbox } => {
                return vec![Cmd::SetAway(openchef_api::AwayWire { on, sandbox })];
            }
            Command::Side => self.side = !self.side,
            Command::View => self.open_view(),
            Command::Events => return self.show_happenings(),
            Command::Debate => return self.toggle_debate(),
            Command::Approvals => return self.open_approvals(),
            Command::Plan => return self.open_plan(),
            Command::Help => self.popup = Some(help_popup()),
            Command::Cancel => return self.target("cancel").map(Cmd::Cancel).into_iter().collect(),
            Command::Retry => return self.target("retry").map(Cmd::Retry).into_iter().collect(),
            Command::Merge => return self.target("merge").map(Cmd::Merge).into_iter().collect(),
            Command::Report => return self.toggle_report(),
            Command::Diff(task) => return self.diff(task),
            Command::Decisions => return self.toggle_decisions(),
            Command::Start => return self.start_daemon(),
            Command::Quit => self.quit = true,
        }
        Vec::new()
    }

    /// The options that differ from the defaults, for the status bar.
    #[must_use]
    pub fn options_summary(&self) -> String {
        let o = &self.options;
        [
            o.mode.as_deref(),
            o.importance.as_deref(),
            o.permissions.as_deref(),
            o.agent.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }
}

fn help_popup() -> Popup {
    let mut lines = vec![
        "Type to talk to Chef; it plans the work with you.".to_owned(),
        String::new(),
    ];
    for (name, arg, what) in COMMANDS {
        let usage = if arg.is_empty() {
            (*name).to_owned()
        } else {
            format!("{name} {arg}")
        };
        if usage.chars().count() > 28 {
            // A long argument list gets its own line, the description under it.
            lines.push(usage);
            lines.push(format!("{:<28} {what}", ""));
        } else {
            lines.push(format!("{usage:<28} {what}"));
        }
    }
    lines.extend([
        String::new(),
        "Keys: ↑↓ history · pgup pgdn scroll · / commands · tab agents and tasks · esc back"
            .to_owned(),
        "      shift+tab /permissions · ctrl+t /mode · ctrl+l /layout · ctrl+b /side".to_owned(),
        "      alt+enter new line in the message".to_owned(),
        "      ctrl+s /quick · ctrl+o /debate · ctrl+e /events · ctrl+c twice /quit".to_owned(),
        "A terminal may keep a ctrl key (VS Code: terminal.integrated".to_owned(),
        ".sendKeybindingsToShell); its command always works.".to_owned(),
    ]);
    Popup {
        title: "help".into(),
        lines,
        diff: false,
        scroll: 0,
    }
}

/// Chef's state, agent, last note and what triggered it (D-046).
pub(crate) fn chef_popup(c: &openchef_api::ChefWire) -> Popup {
    let agent = match (&c.agent, &c.model, &c.effort) {
        (Some(a), Some(m), Some(e)) => format!("{a} ({m}, {e})"),
        (Some(a), _, _) => a.clone(),
        (None, _, _) => "none yet: it starts with your first message".to_owned(),
    };
    let mut lines = vec![
        format!("state     {}", c.state),
        format!("agent     {agent}"),
        format!("turns     {}", c.turns),
    ];
    if c.rotations > 0 {
        lines.push(format!(
            "sessions  {} replaced: their context was full",
            c.rotations
        ));
    }
    if let Some(note) = &c.note {
        lines.push(String::new());
        lines.extend(note.lines().map(str::to_owned));
    }
    if !c.why.is_empty() {
        lines.push(String::new());
        lines.push("asked because:".to_owned());
        lines.extend(c.why.iter().map(|w| format!("  {w}")));
    }
    Popup {
        title: "chef".into(),
        lines,
        diff: false,
        scroll: 0,
    }
}

/// `/quota` as lines: each pool's health, then every window's use and its reset, on the
/// user's clock.
pub(crate) fn quota_popup(
    q: &QuotaResult,
    now: Option<time::OffsetDateTime>,
    offset: time::UtcOffset,
) -> Popup {
    let mut lines = Vec::new();
    for p in &q.pools {
        lines.push(format!("{:<12} {}", p.state.pool, p.health));
        for w in &p.state.windows {
            let reset = w.resets_at.map_or_else(String::new, |at| {
                let clock = at
                    .to_offset(offset)
                    .format(time::macros::format_description!(
                        "[month]-[day] [hour]:[minute]"
                    ))
                    .unwrap_or_default();
                format!(
                    "  resets in {} ({clock})",
                    crate::side::countdown(now, Some(at))
                )
            });
            lines.push(format!(
                "  {:<10} {:>3.0}% used{reset}",
                w.name.replace('_', " "),
                w.utilization * 100.0
            ));
        }
        if p.state.windows.is_empty() {
            lines.push(p.reset_at.map_or_else(
                || "  no data yet: it comes with the first session".to_owned(),
                |at| format!("  resets in {}", crate::side::countdown(now, Some(at))),
            ));
        }
    }
    if lines.is_empty() {
        lines.push(if q.probes.is_empty() {
            "no pools observed yet".into()
        } else {
            "probing…".into()
        });
    }
    Popup {
        title: QUOTA.to_owned(),
        lines,
        diff: false,
        scroll: 0,
    }
}
