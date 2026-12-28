//! A task's events as styled lines, the way `logs -f` prints them (§12.1): streamed text
//! as it comes, one line per tool call, step and verification outcomes, the debate.

use std::collections::BTreeSet;

pub use openchef_core::text::{first_line, sanitize};
use openchef_core::text::{reason, short_sha};
use openchef_engine::{Event, EventKind};
use openchef_runtime::{EventBody, ToolCall};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// Lines of each side an edit shows in the stream.
pub const DIFF_LINES: usize = 4;

/// The most of an event's message the stream shows; the pane wraps it (#248).
const MESSAGE: usize = 600;

/// The lines of one task's events.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Transcript {
    lines: Vec<Line<'static>>,
    /// The last line is agent text still being streamed.
    mid_text: bool,
    /// The requests shown already: a second request event for one is Chef handing it
    /// to the user (D-046), not a second request (#175).
    asked: BTreeSet<i64>,
    /// The attempts of reviewers, critics, arbiters and auditors: their text is the
    /// structured answer the outcome line sums up, so it is not shown (#175).
    debaters: BTreeSet<i64>,
    /// Why the agent or its step stopped, as shown last.
    told: String,
}

fn dim() -> Style {
    Style::new().fg(Color::DarkGray)
}

fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

/// The most telling argument of a tool call: the command for Bash, the path for file
/// tools.
fn tool_summary(tc: &ToolCall) -> String {
    ["command", "file_path", "path", "pattern", "url", "query"]
        .iter()
        .find_map(|k| tc.input[*k].as_str().filter(|v| !v.is_empty()))
        .map_or_else(String::new, |v| first_line(in_worktree(v), 100))
}

/// A path in a task's worktree (`…/worktrees/<project>/<task>/src/a.rs`) as the project
/// sees it; anything else, such as a command, stays as it is.
fn in_worktree(path: &str) -> &str {
    const SEPARATORS: [char; 2] = ['/', '\\'];
    if !path.starts_with(SEPARATORS) && path.get(1..2) != Some(":") {
        return path;
    }
    let Some((_, rest)) = path
        .split_once("/worktrees/")
        .or_else(|| path.split_once("\\worktrees\\"))
    else {
        return path;
    };
    rest.splitn(3, SEPARATORS).nth(2).unwrap_or(path)
}

/// What an approval event asks: the tool and the request's summary.
pub(crate) fn asked(ev: &Event, msg: &str) -> String {
    ev.approval.as_ref().map_or_else(
        || msg.to_owned(),
        |a| match &a.tool {
            Some(tool) => format!("{tool} {}", a.summary),
            None => a.summary.clone(),
        },
    )
}

/// How an approval event was settled: status, by whom, and the request.
pub(crate) fn decided(ev: &Event, msg: &str) -> String {
    ev.approval.as_ref().map_or_else(
        || msg.to_owned(),
        |a| {
            let by = a
                .decided_by
                .map_or_else(String::new, |d| format!(" by {d}"));
            format!("{}{by}: {}", a.status, a.summary)
        },
    )
}

/// The most lines a transcript keeps; older ones are dropped (`openchef logs` reads the
/// whole log). A watch's replay and an agent's long output stay within it.
pub const MAX_LINES: usize = 10_000;

impl Transcript {
    /// How many lines there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The lines.
    #[must_use]
    pub fn lines(&self) -> &[Line<'static>] {
        &self.lines
    }

    /// Adds a dim note of the TUI's own.
    pub fn note(&mut self, text: &str) {
        self.add(Line::styled(format!("· {text}"), dim()));
    }

    fn add(&mut self, line: Line<'static>) -> usize {
        self.mid_text = false;
        self.lines.push(line);
        self.keep_newest();
        1
    }

    /// Drops the oldest lines past [`MAX_LINES`], a tenth at a time so a busy stream
    /// does not shift the whole list on every line.
    fn keep_newest(&mut self) {
        if self.lines.len() > MAX_LINES {
            let over = self.lines.len() - (MAX_LINES - MAX_LINES / 10);
            drop(self.lines.drain(..over));
        }
    }

    fn text(&mut self, s: &str, style: Style) -> usize {
        self.add(Line::styled(sanitize(s), style))
    }

    /// What the agent does now: its newest tool call or check (`Edit  src/a.rs`).
    #[must_use]
    pub fn doing(&self) -> Option<String> {
        self.lines.iter().rev().find_map(|l| {
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            let text = text.trim_start();
            ["● ", "▶ "]
                .iter()
                .find_map(|mark| text.strip_prefix(mark))
                .map(str::to_owned)
        })
    }

    /// Appends `ev`; returns how many lines were added.
    pub fn push(&mut self, ev: &Event) -> usize {
        let msg = ev.message.as_deref().unwrap_or("");
        let step = ev.step.unwrap_or(0);
        let agent = ev.agent.as_deref().unwrap_or("");
        let status = ev.status.as_deref().unwrap_or("");
        match ev.kind {
            EventKind::TaskStatus => self.status(status, msg),
            EventKind::StepStarted => {
                self.text(&format!("▸ Step {step}: {msg}"), bold(Color::Cyan))
            }
            EventKind::AttemptStarted => {
                // #528: what runs (`claude · haiku`); the bare name from an older daemon.
                let runs = Some(msg).filter(|m| !m.is_empty()).unwrap_or(agent);
                self.text(&format!("  agent {runs}"), dim())
            }
            EventKind::Agent => match &ev.runtime {
                Some(r)
                    if matches!(r.body, EventBody::Text(_))
                        && ev.attempt.is_some_and(|a| self.debaters.contains(&a)) =>
                {
                    0
                }
                Some(r) => self.agent(&r.body),
                None => 0,
            },
            EventKind::VerifyStarted => self.text(&format!("  ▶ verify  {msg}"), dim()),
            EventKind::VerifyFinished => match &ev.verify {
                Some(v) if v.passed => self.text(
                    &format!("  ✓ verification {}", v.summary()),
                    Style::new().fg(Color::Green),
                ),
                Some(v) => self.text(
                    &format!("  ✗ verification {}", v.summary()),
                    Style::new().fg(Color::Red),
                ),
                None => 0,
            },
            EventKind::AttemptEnded if status == "succeeded" => 0,
            EventKind::AttemptEnded => {
                self.told = first_line(msg, MESSAGE);
                let stopped = format!("  agent {agent} stopped: {}", self.told);
                self.text(&stopped, bold(crate::view::WARN))
            }
            EventKind::StepFinished if status == "verified" => self.text(
                &format!("  ✓ step {step} done ({})", short_sha(msg)),
                Style::new().fg(Color::Green),
            ),
            EventKind::StepFinished => {
                let why = reason(&mut self.told, &first_line(msg, MESSAGE));
                let failed = format!("  ✗ step {step} failed{why}");
                self.text(&failed, Style::new().fg(Color::Red))
            }
            EventKind::Notice => self.text(&format!("  · {}", first_line(msg, MESSAGE)), dim()),
            // Approval events carry the request itself, not a message.
            EventKind::ApprovalRequested => self.requested(ev, agent, msg),
            EventKind::ApprovalDecided => self.text(
                &format!("  · decided: {}", first_line(&decided(ev, msg), MESSAGE)),
                dim(),
            ),
            EventKind::ReviewStarted => self.debater(ev).text(
                &format!("  ◇ review by {agent} ({msg})"),
                Style::new().fg(Color::Magenta),
            ),
            EventKind::ReviewFinished => self.debate("review", status, msg),
            EventKind::CouncilStarted => self.debater(ev).text(
                &format!("  ◇ plan critique by {agent} ({msg})"),
                Style::new().fg(Color::Magenta),
            ),
            EventKind::CouncilFinished => self.debate("plan council", status, msg),
            EventKind::ArbitrationStarted => self.debater(ev).text(
                &format!("  ◇ arbiter {agent} rules on {msg}"),
                Style::new().fg(Color::Magenta),
            ),
            EventKind::ArbitrationFinished => self.debate("arbiter", status, msg),
            EventKind::Stagnated => self.text(
                &format!("  ! step {step} stagnated: {}", first_line(msg, MESSAGE)),
                bold(crate::view::WARN),
            ),
            EventKind::StepIntegrated => self.integrated(step, status, msg),
            EventKind::AuditStarted => self.debater(ev).text(
                &format!("◇ integration audit by {agent}"),
                Style::new().fg(Color::Magenta),
            ),
            EventKind::AuditFinished => self.debate("integration audit", status, msg),
            EventKind::ChefAction => self.text(
                &format!("  ◉ chef {status}: {}", first_line(msg, MESSAGE)),
                Style::new().fg(Color::Cyan),
            ),
            EventKind::DeferredResumed => self.text(
                &format!(
                    "▸ Deferred request{}: {} ({agent}, {status} session)",
                    ev.approval
                        .as_ref()
                        .map_or_else(String::new, |a| format!(" #{}", a.id)),
                    first_line(ev.approval.as_ref().map_or("", |a| a.summary.as_str()), 100),
                ),
                bold(Color::Cyan),
            ),
            EventKind::DeferredFinished => self.deferred(ev, status, msg),
        }
    }

    /// A request: to Chef first, to the user, or handed from Chef to the user.
    fn requested(&mut self, ev: &Event, agent: &str, msg: &str) -> usize {
        let first = ev.approval.as_ref().is_none_or(|a| self.asked.insert(a.id));
        // #528: what runs for the task, else the event's agent.
        let agent = ev
            .approval
            .as_ref()
            .and_then(|a| a.runs.as_deref())
            .unwrap_or(agent);
        let to = match &ev.approval {
            Some(a) if a.chef => "asks Chef",
            Some(_) if !first => "asks you (Chef passed it on)",
            Some(_) | None => "asks",
        };
        self.text(
            &format!("  ? {agent} {to}: {}", first_line(&asked(ev, msg), MESSAGE)),
            bold(crate::view::WARN),
        )
    }

    /// Notes that `ev` starts a reviewer's, critic's, arbiter's or auditor's attempt.
    fn debater(&mut self, ev: &Event) -> &mut Self {
        if let Some(a) = ev.attempt {
            let _new = self.debaters.insert(a);
        }
        self
    }

    /// A deferred turn's outcome (R7.2).
    fn deferred(&mut self, ev: &Event, status: &str, msg: &str) -> usize {
        let id = ev
            .approval
            .as_ref()
            .map_or_else(String::new, |a| format!(" #{}", a.id));
        match status {
            "committed" => self.text(
                &format!("  ✓ deferred request{id} done ({})", short_sha(msg)),
                Style::new().fg(Color::Green),
            ),
            "cancelled" => self.text(&format!("  ✖ deferred request{id} cancelled"), dim()),
            _ => self.text(
                &format!(
                    "  ✗ deferred request{id} failed: {}",
                    first_line(msg, MESSAGE)
                ),
                Style::new().fg(Color::Red),
            ),
        }
    }

    fn status(&mut self, status: &str, msg: &str) -> usize {
        if status == "running" {
            self.told.clear();
        }
        let (text, style) = match status {
            "running" if msg.is_empty() || msg == "created" => return 0,
            "running" => (format!("◆ running ({msg})"), dim()),
            "done" if !msg.is_empty() => (format!("✔ done · {msg}"), bold(Color::Green)),
            "done" => ("✔ done".to_owned(), bold(Color::Green)),
            "awaiting_approval" => (
                format!("⏸ awaiting approval {msg}"),
                bold(crate::view::WARN),
            ),
            "waiting_quota" => (
                format!("⏸ {}: {msg}", openchef_api::wait_label(msg)),
                bold(crate::view::WARN),
            ),
            "needs_attention" => (
                format!("! needs attention{}", reason(&mut self.told, msg)),
                bold(Color::Red),
            ),
            "failed" => (
                format!("✖ failed{}", reason(&mut self.told, msg)),
                bold(Color::Red),
            ),
            "cancelled" => ("✖ cancelled".to_owned(), bold(Color::Red)),
            other => (format!("◆ {other}"), dim()),
        };
        self.text(text.trim_end(), style)
    }

    fn agent(&mut self, body: &EventBody) -> usize {
        match body {
            EventBody::Text(t) if !t.is_empty() => self.stream(t),
            EventBody::ToolCall(tc) => {
                let added = self.add(Line::from(vec![
                    Span::styled("  ● ", Style::new().fg(Color::Blue)),
                    Span::styled(tc.name.clone(), bold(Color::Blue)),
                    Span::raw(format!("  {}", tool_summary(tc))),
                ]));
                added + self.diff(tc)
            }
            EventBody::ToolResult(r) if r.is_error => self.text(
                &format!("    ⎿ error: {}", first_line(&r.output, 120)),
                Style::new().fg(Color::Red),
            ),
            EventBody::Quota(q) if q.exhausted => {
                self.text("  · quota exhausted", bold(crate::view::WARN))
            }
            EventBody::TurnFailed(f) => self.text(
                &format!(
                    "  · turn ended: {} {}",
                    f.kind.as_str(),
                    first_line(&f.message, MESSAGE)
                ),
                bold(crate::view::WARN),
            ),
            EventBody::Text(_)
            | EventBody::ToolResult(_)
            | EventBody::Quota(_)
            | EventBody::TurnCompleted(_) => 0,
        }
    }

    /// A short diff under a file edit: the replaced lines in red, the new in green, at
    /// most [`DIFF_LINES`] of each; a written file as its line count.
    fn diff(&mut self, tc: &ToolCall) -> usize {
        let str_of = |v: &serde_json::Value, k: &str| v[k].as_str().map(str::to_owned);
        let (old, new) = match tc.name.as_str() {
            "Edit" => (
                str_of(&tc.input, "old_string"),
                str_of(&tc.input, "new_string"),
            ),
            "MultiEdit" => {
                let first = &tc.input["edits"][0];
                (str_of(first, "old_string"), str_of(first, "new_string"))
            }
            "Write" => {
                let n = tc.input["content"]
                    .as_str()
                    .map_or(0, |c| c.lines().count());
                return self.text(&format!("    + {n} lines"), Style::new().fg(Color::Green));
            }
            _ => return 0,
        };
        let mut added = 0;
        for (text, sign, color) in [(old, '-', Color::Red), (new, '+', Color::Green)] {
            let Some(text) = text else { continue };
            let lines: Vec<&str> = text.lines().collect();
            for l in lines.iter().take(DIFF_LINES) {
                added += self.text(
                    &format!("    {sign} {}", first_line(l, 100)),
                    Style::new().fg(color),
                );
            }
            if lines.len() > DIFF_LINES {
                added += self.text(
                    &format!("    {sign} … {} more", lines.len() - DIFF_LINES),
                    dim(),
                );
            }
        }
        added
    }

    /// Streamed text: continues the open line until a newline; blank lines are dropped
    /// to keep the stream compact.
    fn stream(&mut self, t: &str) -> usize {
        let mut added = 0;
        for (i, part) in t.split('\n').enumerate() {
            if i > 0 {
                self.mid_text = false;
            }
            if part.is_empty() {
                continue;
            }
            let clean = sanitize(part);
            match self.lines.last_mut() {
                Some(last) if self.mid_text => last.spans.push(Span::raw(clean)),
                _ => {
                    self.lines.push(Line::raw(format!("  {clean}")));
                    self.keep_newest();
                    added += 1;
                    self.mid_text = true;
                }
            }
        }
        added
    }

    fn debate(&mut self, what: &str, status: &str, msg: &str) -> usize {
        let (text, style) = match status {
            "clean" | "locked" => (
                format!("  ◇ {what}: no blockers or majors ({msg})"),
                Style::new().fg(Color::Magenta),
            ),
            "skipped" => (
                format!("  ◇ {what} skipped: {}", first_line(msg, MESSAGE)),
                dim(),
            ),
            "fixing" => (
                format!("  ! {what}: {}", first_line(msg, MESSAGE)),
                bold(crate::view::WARN),
            ),
            _ => (
                format!("  ◇ {what}: {}", first_line(msg, MESSAGE)),
                Style::new().fg(Color::Magenta),
            ),
        };
        self.text(&text, style)
    }

    fn integrated(&mut self, step: u32, status: &str, msg: &str) -> usize {
        match status {
            "integrated" => self.text(
                &format!("  ⇢ step {step} integrated ({msg})"),
                Style::new().fg(Color::Green),
            ),
            "conflict" => self.text(
                &format!("  ! step {step} conflicts in {msg}; sent back"),
                bold(crate::view::WARN),
            ),
            _ => self.text(
                &format!(
                    "  ! step {step} fails verification on the integrated work ({msg}); sent back"
                ),
                bold(crate::view::WARN),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    /// A worktree's path says nothing to the user: the file in it does.
    #[test]
    fn paths_in_a_worktree_are_the_projects() {
        let at = super::in_worktree;
        assert_eq!(at("/h/worktrees/shop-9d/dqa84/src/a.rs"), "src/a.rs");
        assert_eq!(at(r"C:\h\worktrees\shop-9d\dqa84\src\a.rs"), r"src\a.rs");
        assert_eq!(at("/work/repo/src/a.rs"), "/work/repo/src/a.rs");
        assert_eq!(at("cat /h/worktrees/a/b/c"), "cat /h/worktrees/a/b/c");
    }
}
