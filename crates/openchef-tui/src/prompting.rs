//! What the input line does (R6.2): editing keys, and a submitted line turned into a
//! daemon call or a change of options.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::{QuotaResult, RunParams};

use crate::app::{App, Cmd, Focus, Popup};
use crate::input::{self, COMMANDS, Command, parse};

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
            KeyCode::Esc => self.zoom = false,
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
            KeyCode::Up => self.input.recall(true),
            KeyCode::Down => self.input.recall(false),
            _ => {}
        }
        Vec::new()
    }

    /// A paste (R6.6): one line, into a question's answer box when one is open,
    /// otherwise into the input. It never submits and never picks a choice.
    pub(crate) fn paste(&mut self, text: &str) -> Vec<Cmd> {
        let line = crate::keys::one_line(text);
        if line.is_empty() || self.popup.is_some() {
            return Vec::new();
        }
        if self.modal.is_some() {
            self.paste_answer(&line);
            return Vec::new();
        }
        self.focus = Focus::Input;
        self.edited_with(|l| l.insert_str(&line));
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

    fn submit(&mut self) -> Vec<Cmd> {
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

    fn params(&self, prompt: String) -> RunParams {
        RunParams {
            prompt,
            dir: self.cwd.clone(),
            agent: self.options.agent.clone(),
            permission_mode: self.options.permissions.clone(),
            importance: self.options.importance.clone(),
            sandbox: self.sandbox,
            ..RunParams::default()
        }
    }

    /// The opened task, or a notice that one is needed.
    fn target(&mut self, verb: &str) -> Option<String> {
        let id = self.opened.as_ref().map(|o| o.id.clone());
        if id.is_none() {
            self.notice = Some(format!("open a task to {verb} it"));
        }
        id
    }

    fn command(&mut self, c: Command) -> Vec<Cmd> {
        // A new conversation belongs to a folder: the one the request names, if any.
        let finds = if let Command::Run(text) = &c {
            Some(text)
        } else if let Command::Say(text) = &c
            && self.chat.id.is_none()
        {
            Some(text)
        } else {
            None
        };
        if let Some(text) = finds {
            let text = text.clone();
            return vec![Cmd::FindProject {
                request: c,
                text,
                cwd: self.cwd.clone(),
            }];
        }
        self.start(c)
    }

    /// The daemon's answer to [`Cmd::FindProject`]: offer the projects the request
    /// named, or run it where the TUI is (D-053).
    pub(crate) fn projects_found(&mut self, request: Command, dirs: Vec<String>) -> Vec<Cmd> {
        if dirs.is_empty() {
            return self.start(request);
        }
        self.offer = Some(crate::app::Offer {
            dirs,
            at: 0,
            request,
        });
        Vec::new()
    }

    /// `enter` runs the offered request in the folder it named, `tab` shows the next
    /// project it may mean, `esc` runs it here; other keys leave the question open
    /// (D-049, D-053).
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: only enter and esc answer"
    )]
    pub(crate) fn offer_key(&mut self, k: KeyCode) -> Vec<Cmd> {
        let Some(offer) = self.offer.take() else {
            return Vec::new();
        };
        match k {
            KeyCode::Enter => {
                let mut cmds = offer
                    .dirs
                    .get(offer.at)
                    .map_or_else(Vec::new, |dir| self.move_to(std::path::Path::new(dir)));
                cmds.extend(self.start(offer.request));
                cmds
            }
            KeyCode::Tab => {
                self.offer = Some(crate::app::Offer {
                    at: (offer.at + 1) % offer.dirs.len().max(1),
                    ..offer
                });
                Vec::new()
            }
            KeyCode::Esc => self.start(offer.request),
            _ => {
                self.offer = Some(offer);
                Vec::new()
            }
        }
    }

    /// New tasks run in `dir` from now on; its kind follows from the session, which
    /// runs git off the input loop (#105).
    fn move_to(&mut self, dir: &std::path::Path) -> Vec<Cmd> {
        self.cwd_kind = None;
        self.cwd = dir.to_string_lossy().into_owned();
        self.notice = Some(format!("new tasks run in {}", self.cwd));
        vec![Cmd::FolderKind(self.cwd.clone())]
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
            Command::Cd(arg) => {
                match crate::folders::resolve(&arg, std::path::Path::new(&self.cwd)) {
                    Ok(dir) => return self.move_to(&dir),
                    Err(why) => self.notice = Some(why),
                }
            }
            Command::Say(text) => return self.say(text),
            Command::Run(prompt) => {
                return vec![Cmd::Start {
                    pipeline: false,
                    params: self.params(prompt),
                }];
            }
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
            Command::Quota => {
                self.quota_popup = true;
                return vec![Cmd::Quota];
            }
            Command::Layout(l) => self.set_layout(l),
            Command::Model => return self.open_models(),
            Command::New => return self.new_conversation(),
            Command::Resume => return self.open_resume(),
            Command::Settings => return self.open_settings(),
            Command::Sandbox => return self.open_sandbox(),
            Command::Away { on, sandbox } => {
                return vec![Cmd::SetAway(openchef_api::AwayWire { on, sandbox })];
            }
            Command::Side => self.side = !self.side,
            Command::Events => self.show_happenings(),
            Command::Debate => self.toggle_debate(),
            Command::Approvals => self.open_approvals(),
            Command::Plan => return self.open_plan(),
            Command::Help => self.popup = Some(help_popup()),
            Command::Cancel => return self.target("cancel").map(Cmd::Cancel).into_iter().collect(),
            Command::Retry => return self.target("retry").map(Cmd::Retry).into_iter().collect(),
            Command::Merge => return self.target("merge").map(Cmd::Merge).into_iter().collect(),
            Command::Report => return self.toggle_report(),
            Command::Decisions => self.toggle_decisions(),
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
        "/run starts a single-step task yourself.".to_owned(),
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
        "Keys: ↑↓ history · / commands · tab agents and tasks · esc back".to_owned(),
        "      shift+tab /permissions · ctrl+t /mode · ctrl+l /layout · ctrl+b /side".to_owned(),
        "      ctrl+o /debate · ctrl+e /events · ctrl+c twice /quit".to_owned(),
        "A terminal may keep a ctrl key (VS Code: terminal.integrated".to_owned(),
        ".sendKeybindingsToShell); its command always works.".to_owned(),
    ]);
    Popup {
        title: "help".into(),
        lines,
        scroll: 0,
    }
}

/// `/quota` as lines: each pool's health and, when exhausted, its reset.
/// Chef's state, agent, last note and what triggered it (D-046).
pub(crate) fn chef_popup(c: &openchef_api::ChefWire) -> Popup {
    let agent = match (&c.agent, &c.model, &c.effort) {
        (Some(a), Some(m), Some(e)) => format!("{a} ({m}, {e})"),
        (Some(a), _, _) => a.clone(),
        (None, _, _) => "none yet".to_owned(),
    };
    let mut lines = vec![
        format!("state     {}", c.state),
        format!("agent     {agent}"),
        format!("turns     {} ({} rotations)", c.turns, c.rotations),
    ];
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
        scroll: 0,
    }
}

pub(crate) fn quota_popup(q: &QuotaResult) -> Popup {
    let mut lines: Vec<String> = q
        .pools
        .iter()
        .map(|p| {
            let reset = p
                .reset_at
                .and_then(|t| {
                    t.format(&time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .map_or_else(String::new, |t| format!("  resets {t}"));
            format!("{:<20} {}{reset}", p.state.pool, p.health)
        })
        .collect();
    if lines.is_empty() {
        lines.push(if q.probes.is_empty() {
            "no pools observed yet".into()
        } else {
            "probing…".into()
        });
    }
    Popup {
        title: "quota".into(),
        lines,
        scroll: 0,
    }
}
