//! The CLIs screen (2026-12-18): which agent CLIs OpenChef can use, and for each one
//! that it cannot, why (not installed, not signed in, no quota left, a version it does
//! not support), with how to fix it and a check again. Opened from the quota on the
//! bottom line; the bottom line says when one needs a look.

use openchef_config::{Login, Runtime, RuntimeStatus};
use openchef_quota::Health;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::{App, Cmd};
use crate::click::Target;
use crate::view::{ACCENT, dim};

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

    fn standing(&self, s: &RuntimeStatus) -> Standing {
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
        let quota = pool(s.runtime).and_then(|p| self.pool_quota(p));
        if let Some(q) = quota.filter(|q| q.health == Health::Exhausted) {
            let reset = crate::side::countdown(self.now, q.reset_at);
            let when = if reset.is_empty() {
                String::new()
            } else {
                format!(" It resets in {reset}.")
            };
            return bad(
                "Signed in, but no quota left".to_owned(),
                Some(format!(
                    "Its plan has no quota left now.{when} Chef gives its steps to the others meanwhile."
                )),
            );
        }
        if s.confined_only {
            return Standing {
                mark: "◐",
                style: Style::new().fg(Color::Yellow),
                summary: "Works only in its own copy".to_owned(),
                fix: Some(
                    "It decides its own edits, so OpenChef runs it only in a separate copy and never as Chef."
                        .to_owned(),
                ),
            };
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
        self.clis.as_ref().map_or(0, |list| {
            list.iter()
                .filter(|s| s.found && self.standing(s).mark == "!")
                .count()
        })
    }

    /// Opens the screen and checks every CLI again.
    pub(crate) fn open_clis(&mut self) -> Vec<Cmd> {
        self.clis_open = true;
        self.clis = None;
        self.cli_row = None;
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
    let Some(list) = &app.clis else {
        f.render_widget(
            Paragraph::new(Line::styled(" checking each CLI…", dim())),
            Rect::new(x, y, width, 1),
        );
        return;
    };
    for (i, s) in list.iter().enumerate() {
        let st = app.standing(s);
        let open = app.cli_row == Some(i) && st.fix.is_some();
        let mut lines = vec![Line::from(vec![
            Span::styled(format!(" {} ", st.mark), st.style),
            Span::styled(name(s.runtime), Style::new().add_modifier(Modifier::BOLD)),
            Span::styled(
                s.version
                    .as_deref()
                    .map_or_else(String::new, |v| format!("  {v}")),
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
        let quota = pool(s.runtime)
            .and_then(|p| app.pool_quota(p))
            .and_then(|q| {
                q.state
                    .windows
                    .iter()
                    .map(|w| w.utilization)
                    .reduce(f64::max)
            })
            .map_or_else(String::new, |u| format!(" · {:.0}% used", u * 100.0));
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
        if room == 0 {
            break;
        }
        let at = Rect::new(x, y, width, high.min(room));
        app.hits.borrow_mut().push((at, Target::Cli(i)));
        f.render_widget(Paragraph::new(lines), at);
        y = y.saturating_add(high);
    }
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
