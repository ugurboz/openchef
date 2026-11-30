//! What the input line does (R6.2): editing keys, and a submitted line turned into a
//! daemon call or a change of options.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use openchef_api::{QuotaResult, RunParams};

use crate::app::{App, Cmd, Popup};
use crate::input::{COMMANDS, Command, parse};

impl App {
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn input_key(&mut self, k: KeyEvent) -> Vec<Cmd> {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => {
                self.focus = self.back_to;
            }
            KeyCode::Enter => return self.submit(),
            KeyCode::Char('u') if ctrl => self.input.set(""),
            KeyCode::Char('a') if ctrl => self.input.edge(false),
            KeyCode::Char('e') if ctrl => self.input.edge(true),
            KeyCode::Char(c) if !ctrl => self.input.insert(c),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left => self.input.step(-1),
            KeyCode::Right => self.input.step(1),
            KeyCode::Home => self.input.edge(false),
            KeyCode::End => self.input.edge(true),
            KeyCode::Up => self.input.recall(true),
            KeyCode::Down => self.input.recall(false),
            KeyCode::Tab => self.complete(),
            _ => {}
        }
        Vec::new()
    }

    /// Completes a slash command when exactly one matches what was typed.
    fn complete(&mut self) {
        if let [only] = crate::input::completions(self.input.text()).as_slice() {
            self.input.set(&format!("{} ", only.0));
        }
    }

    fn submit(&mut self) -> Vec<Cmd> {
        let Some(line) = self.input.submit() else {
            self.focus = self.back_to;
            return Vec::new();
        };
        self.focus = self.back_to;
        match parse(&line) {
            Ok(c) => self.command(c),
            Err(why) => {
                self.notice = Some(why);
                Vec::new()
            }
        }
    }

    fn params(&self, prompt: String) -> RunParams {
        RunParams {
            prompt,
            dir: self.cwd.clone(),
            agent: self.options.agent.clone(),
            permission_mode: self.options.permissions.clone(),
            importance: self.options.importance.clone(),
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
        let set = |what: &str, v: Option<&str>| {
            format!("{what} for new tasks: {}", v.unwrap_or("default"))
        };
        match c {
            Command::Pipeline(prompt) => {
                let mut params = self.params(prompt);
                params.mode.clone_from(&self.options.mode);
                return vec![Cmd::Start {
                    pipeline: true,
                    params,
                }];
            }
            Command::Run(prompt) => {
                return vec![Cmd::Start {
                    pipeline: false,
                    params: self.params(prompt),
                }];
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
            Command::Help => self.popup = Some(help_popup()),
            Command::Cancel => return self.target("cancel").map(Cmd::Cancel).into_iter().collect(),
            Command::Retry => return self.target("retry").map(Cmd::Retry).into_iter().collect(),
            Command::Merge => return self.target("merge").map(Cmd::Merge).into_iter().collect(),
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
        "Type a request and press Enter to start a pipeline.".to_owned(),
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
        "Keys: ↑↓ move · enter open · esc back · / or i type · ctrl-c quit".to_owned(),
    ]);
    Popup {
        title: "help".into(),
        lines,
    }
}

/// `/quota` as lines: each pool's health and, when exhausted, its reset.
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
        lines.push("no pools observed yet".into());
    }
    Popup {
        title: "quota".into(),
        lines,
    }
}
