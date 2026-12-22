//! The CLIs screen (2026-12-18): which agent CLIs OpenChef can use, and for each one
//! that it cannot, why (not installed, not signed in, no quota left, a version it does
//! not support), with how to fix it and a check again. Opened from the quota on the
//! bottom line; the bottom line says when one needs a look.

use openchef_api::CliFailureWire;
use openchef_config::{AcpAgent, Login, Runtime, RuntimeStatus};
use openchef_quota::Health;
use openchef_runtime::FailureKind;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, Cmd};
use crate::click::Target;
use crate::view::{ACCENT, dim};

/// What a check found: the CLIs OpenChef drives itself, then the registry's agents
/// installed here. The daemon checks them where its agents start (#575), and shakes
/// hands with each ACP agent; without it they are only found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Detected {
    /// Claude Code, Codex, Antigravity, OpenCode, Cursor CLI.
    pub native: Vec<RuntimeStatus>,
    /// ACP agents of the registry (D-095), such as Qwen Code.
    pub acp: Vec<AcpAgent>,
    /// Why the daemon did not check: the ACP agents' sign-in is not known then.
    pub unchecked: Option<String>,
    /// The CLIs whose last turn failed for their account (#593, #594): the daemon
    /// keeps them until a turn on the CLI works.
    pub failed: Vec<CliFailureWire>,
}

impl Detected {
    /// Detects every CLI on this computer, without the daemon (`why` it did not check):
    /// runs each one's version and sign-in check, and only finds the ACP agents.
    #[must_use]
    pub fn here(why: String) -> Self {
        let detector = openchef_config::Detector::system();
        // An embedded registry that does not parse lists no ACP agent.
        let registry = openchef_config::acp_registry::embedded().unwrap_or_default();
        Self {
            native: detector.detect(),
            acp: detector
                .acp_agents(&registry)
                .into_iter()
                .map(AcpAgent::found)
                .collect(),
            unchecked: Some(why),
            failed: Vec::new(),
        }
    }
}

impl From<openchef_api::ClisCheckWire> for Detected {
    fn from(w: openchef_api::ClisCheckWire) -> Self {
        Self {
            native: w.native,
            acp: w.acp,
            unchecked: None,
            failed: w.failed,
        }
    }
}

/// Why the CLIs were checked here, not by the daemon.
const NO_DAEMON: &str = "The daemon is not running";

/// How one CLI stands.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Standing {
    /// `●` ready, `◐` limited, `!` cannot work, `○` not installed.
    mark: &'static str,
    style: Style,
    /// One line under its name.
    summary: String,
    /// What to do about it, when anything.
    fix: Option<String>,
}

/// The CLI's name as people know it.
fn name(rt: Runtime) -> &'static str {
    match rt {
        Runtime::Claude => "Claude Code",
        Runtime::Codex => "Codex",
        Runtime::Agy => "Antigravity",
        Runtime::OpenCode => "OpenCode",
        Runtime::Cursor => "Cursor CLI",
        Runtime::Acp => "ACP agent",
    }
}

/// The quota pool a CLI spends by default.
fn pool(rt: Runtime) -> Option<&'static str> {
    match rt {
        Runtime::Claude => Some("claude"),
        Runtime::Codex => Some("chatgpt"),
        Runtime::Agy => Some("google"),
        Runtime::OpenCode => Some("opencode"),
        Runtime::Cursor => Some("cursor"),
        Runtime::Acp => None,
    }
}

impl App {
    /// The pool's reading, when the daemon has one.
    fn pool_quota(&self, name: &str) -> Option<&openchef_api::PoolQuota> {
        self.quota
            .as_ref()?
            .pools
            .iter()
            .find(|p| p.state.pool == name)
    }

    /// An ACP agent: its handshake says whether it is signed in (#575), its pool
    /// whether it has quota. Unchecked when the daemon could not shake hands with it.
    fn acp_standing(&self, a: &AcpAgent, checked: bool, failed: &[CliFailureWire]) -> Standing {
        let bad = |summary: &str, fix: String| Standing {
            mark: "!",
            style: Style::new().fg(Color::Yellow),
            summary: summary.to_owned(),
            fix: Some(fix),
        };
        if let Some(q) = self
            .pool_quota(&a.id)
            .filter(|q| q.health == Health::Exhausted)
        {
            return self.out_of_quota(q);
        }
        if !checked {
            return Standing {
                mark: "●",
                style: Style::new().fg(Color::Green),
                summary: "Installed · its sign-in is checked when it first runs".to_owned(),
                fix: None,
            };
        }
        let said = a.problem.clone().unwrap_or_default();
        if a.version.is_none() && !a.signed_in {
            return bad("Installed, but OpenChef cannot use it", said);
        }
        if !a.signed_in {
            let command = command_of(a);
            let words = if said.is_empty() {
                String::new()
            } else {
                format!("It says: {said}. ")
            };
            return bad(
                "Not signed in",
                format!("{words}Run `{command}` once and sign in, then Check again."),
            );
        }
        if let Some(st) = account_failure(failed, &a.id, &command_of(a), true) {
            return st;
        }
        if a.confined_only {
            return confined();
        }
        Standing {
            mark: "●",
            style: Style::new().fg(Color::Green),
            summary: "Signed in".to_owned(),
            fix: None,
        }
    }

    fn out_of_quota(&self, q: &openchef_api::PoolQuota) -> Standing {
        let reset = crate::side::countdown(self.now, q.reset_at);
        let when = if reset.is_empty() {
            " Its plan may have none: check the account.".to_owned()
        } else {
            format!(" It resets in {reset}.")
        };
        Standing {
            mark: "!",
            style: Style::new().fg(Color::Yellow),
            summary: "No quota left".to_owned(),
            fix: Some(format!(
                "Its plan has no quota left now.{when} Chef gives its steps to the others meanwhile."
            )),
        }
    }

    fn standing(&self, s: &RuntimeStatus, failed: &[CliFailureWire]) -> Standing {
        let bad = |summary: String, fix: Option<String>| Standing {
            mark: "!",
            style: Style::new().fg(Color::Yellow),
            summary,
            fix,
        };
        if !s.found {
            return Standing {
                mark: "○",
                style: dim(),
                summary: "Not installed".to_owned(),
                fix: Some(format!(
                    "`{}` is not on this computer's PATH. Install it, then Check again.",
                    s.binary
                )),
            };
        }
        if let Some(p) = &s.problem {
            return bad(
                "Installed, but OpenChef cannot use it".to_owned(),
                Some(p.clone()),
            );
        }
        if s.login == Login::LoggedOut {
            let how = s
                .login_detail
                .clone()
                .unwrap_or_else(|| format!("Run `{}` once and sign in.", s.binary));
            return bad(
                "Not signed in".to_owned(),
                Some(format!("{how} Then Check again.")),
            );
        }
        if let Some(st) = account_failure(failed, s.runtime.as_str(), &s.binary, false) {
            return st;
        }
        let quota = pool(s.runtime).and_then(|p| self.pool_quota(p));
        if let Some(q) = quota.filter(|q| q.health == Health::Exhausted) {
            return self.out_of_quota(q);
        }
        if s.confined_only {
            return confined();
        }
        let signed = match s.login {
            Login::LoggedIn => "Signed in",
            Login::LoggedOut | Login::Unknown => "Ready",
        };
        Standing {
            mark: "●",
            style: Style::new().fg(Color::Green),
            summary: signed.to_owned(),
            fix: None,
        }
    }

    /// How many installed CLIs cannot work now: the bottom line asks for a look.
    #[must_use]
    pub fn clis_needing_a_look(&self) -> usize {
        self.clis.as_ref().map_or(0, |d| {
            let native = d
                .native
                .iter()
                .filter(|s| s.found && self.standing(s, &d.failed).mark == "!")
                .count();
            let checked = d.unchecked.is_none();
            let acp = d
                .acp
                .iter()
                .filter(|a| self.acp_standing(a, checked, &d.failed).mark == "!")
                .count();
            native + acp
        })
    }

    /// Moves the CLIs screen by `by` CLIs (#645), never past the last one.
    pub(crate) fn scroll_clis(&mut self, up: bool, by: usize) {
        let last = self.clis_count.get().saturating_sub(1);
        self.clis_scroll = if up {
            self.clis_scroll.saturating_sub(by)
        } else {
            (self.clis_scroll + by).min(last)
        };
    }

    /// Opens the screen and checks every CLI again.
    pub(crate) fn open_clis(&mut self) -> Vec<Cmd> {
        self.clis_open = true;
        self.clis_scroll = 0;
        self.clis = None;
        self.cli_row = None;
        if self.link != crate::app::Link::Up {
            // Without the daemon the screen still works: the CLIs are checked here.
            return vec![Cmd::ClisHere(NO_DAEMON.to_owned()), Cmd::Quota];
        }
        vec![Cmd::Clis, Cmd::Quota]
    }

    /// A row's details open or close.
    pub(crate) fn toggle_cli(&mut self, row: usize) {
        self.cli_row = if self.cli_row == Some(row) {
            None
        } else {
            Some(row)
        };
    }
}

/// The command that starts an ACP agent, to sign in with.
fn command_of(a: &AcpAgent) -> String {
    a.path
        .file_stem()
        .map_or_else(|| a.id.clone(), |s| s.to_string_lossy().into_owned())
}

/// A turn on `cli` failed for its account (#593, #594). Its own check may still pass
/// (a stored login, a handshake), so this wins over "Signed in"; a lost login over a
/// model the plan lacks. `/model` lists no models for an ACP agent (#632).
fn account_failure(
    failed: &[CliFailureWire],
    cli: &str,
    command: &str,
    acp: bool,
) -> Option<Standing> {
    let mine = || failed.iter().filter(|f| f.cli == cli);
    let f = mine()
        .find(|f| f.kind == FailureKind::Auth)
        .or_else(|| mine().next_back())?;
    let until = "OpenChef shows this until a turn on it works.";
    let (summary, fix) = if f.kind == FailureKind::NotInPlan {
        let model = f.model.as_deref().map_or_else(
            || "its default model".to_owned(),
            |m| format!("the model {m}"),
        );
        let other = if acp {
            "Set `model` on its agent in config.toml, or ask Chef for another model"
        } else {
            "Choose another model for its agent in /model"
        };
        (
            format!("Its plan does not include {model}"),
            format!(
                "It said: {}. {other}, or change the plan. {until}",
                f.message
            ),
        )
    } else {
        (
            "Its sign-in failed on the last turn".to_owned(),
            format!(
                "It said: {}. Sign in again (run `{command}`), then retry the task. {until}",
                f.message
            ),
        )
    };
    Some(Standing {
        mark: "!",
        style: Style::new().fg(Color::Yellow),
        summary,
        fix: Some(fix),
    })
}

/// A CLI that decides its own edits (D-102, D-107).
fn confined() -> Standing {
    Standing {
        mark: "◐",
        style: Style::new().fg(Color::Yellow),
        summary: "Works only in its own copy".to_owned(),
        fix: Some(
            "It decides its own edits, so OpenChef runs it only in a separate copy and never as Chef."
                .to_owned(),
        ),
    }
}

/// One row per CLI: its name, version, quota pool and how it stands.
fn rows(app: &App, found: &Detected) -> Vec<(String, Option<String>, Option<String>, Standing)> {
    let checked = found.unchecked.is_none();
    found
        .native
        .iter()
        .map(|s| {
            (
                name(s.runtime).to_owned(),
                s.version.clone(),
                pool(s.runtime).map(str::to_owned),
                app.standing(s, &found.failed),
            )
        })
        .chain(found.acp.iter().map(|a| {
            (
                a.name.clone(),
                a.version.clone(),
                Some(a.id.clone()),
                app.acp_standing(a, checked, &found.failed),
            )
        }))
        .collect()
}

/// The screen: one row per CLI, its details under it when opened.
pub(crate) fn screen(app: &App, f: &mut Frame<'_>, area: Rect) {
    let width = area.width.min(92);
    let x = area.x + (area.width - width) / 2;
    let mut y = area.y + 1;
    let head = crate::click::line(
        vec![
            (
                Span::styled(" CLIs", Style::new().add_modifier(Modifier::BOLD)),
                None,
            ),
            (Span::styled("  the agents OpenChef can use", dim()), None),
            (Span::raw("   "), None),
            (
                Span::styled("Check again", Style::new().fg(ACCENT)),
                Some(Target::CheckClis),
            ),
            (Span::raw("   "), None),
            (Span::styled("Close", dim()), Some(Target::CloseClis)),
        ],
        Rect::new(x, y, width, 1),
        &app.hits,
    );
    f.render_widget(Paragraph::new(head), Rect::new(x, y, width, 1));
    y += 2;
    let Some(found) = &app.clis else {
        f.render_widget(
            Paragraph::new(Line::styled(" checking each CLI…", dim())),
            Rect::new(x, y, width, 1),
        );
        return;
    };
    if let Some(why) = &found.unchecked {
        f.render_widget(
            Paragraph::new(Line::styled(
                format!(" {why} · the ACP agents' sign-in is checked when they first run"),
                Style::new().fg(Color::Yellow),
            )),
            Rect::new(x, y, width, 1),
        );
        y += 2;
    }
    let all = rows(app, found);
    app.clis_count.set(all.len());
    let more = Paragraph::new(Line::styled(" ↑ more · wheel or ↑↓", dim()));
    (app.clis_scroll > 0).then(|| f.render_widget(more, Rect::new(x, y - 1, width, 1)));
    for (i, (title, version, pool_name, st)) in all.into_iter().enumerate().skip(app.clis_scroll) {
        let open = app.cli_row == Some(i) && st.fix.is_some();
        let mut lines = vec![Line::from(vec![
            Span::styled(format!(" {} ", st.mark), st.style),
            Span::styled(title, Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(
                version.map_or_else(String::new, |v| format!("  {v}")),
                dim(),
            ),
            Span::styled(
                match (&st.fix, open) {
                    (Some(_), false) => "   Why? ▾",
                    (Some(_), true) => "   Less ▴",
                    (None, _) => "",
                },
                Style::new().fg(ACCENT),
            ),
        ])];
        let quota = used(app, pool_name.as_deref());

        lines.push(Line::styled(
            format!("   {}{quota}", st.summary),
            if st.mark == "!" { st.style } else { dim() },
        ));
        if open && let Some(fix) = &st.fix {
            for l in textwrap(fix, usize::from(width).saturating_sub(6)) {
                lines.push(Line::raw(format!("   {l}")));
            }
        }
        lines.push(Line::raw(""));
        let high = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let room = area.bottom().saturating_sub(y);
        if high > room {
            // Cut off: the last row of the screen says the rest is below.
            let below = Paragraph::new(Line::styled(" ↓ more · wheel or ↑↓", dim()));
            let last = Rect::new(x, area.bottom().saturating_sub(1), width, 1);
            if room > 1 {
                let at = Rect::new(x, y, width, room - 1);
                app.hits.borrow_mut().push((at, Target::Cli(i)));
                f.render_widget(Paragraph::new(lines), at);
            }
            f.render_widget(below, last);
            break;
        }
        let at = Rect::new(x, y, width, high.min(room));
        app.hits.borrow_mut().push((at, Target::Cli(i)));
        f.render_widget(Paragraph::new(lines), at);
        y = y.saturating_add(high);
    }
}

/// How much of `pool`'s quota is used, as " · 40% used", or nothing when unknown.
fn used(app: &App, pool: Option<&str>) -> String {
    pool.and_then(|p| app.pool_quota(p))
        .and_then(|q| {
            q.state
                .windows
                .iter()
                .map(|w| w.utilization)
                .reduce(f64::max)
        })
        .map_or_else(String::new, |u| format!(" · {:.0}% used", u * 100.0))
}

/// `text` in lines of at most `width` characters, broken at spaces.
fn textwrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            out.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}
