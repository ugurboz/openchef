//! Prints engine events for people (D-014): streamed text as it arrives, one line per
//! tool call, verification and step outcomes. `run` and `logs -f` share it, so both
//! always show the same thing. With `json` it prints one event per line instead.

use std::io::{self, Write};

use openchef_core::{Approval, ApprovalKind, ApprovalStatus, AttemptStatus, DecidedBy, StepStatus};
use openchef_engine::{Event, EventKind};
use openchef_runtime::{EventBody, ToolCall};
use time::OffsetDateTime;

/// Renders a stream of events to a writer.
pub(crate) struct Renderer<'w> {
    w: &'w mut dyn Write,
    json: bool,
    quiet: bool,
    /// Agent text is being streamed without a trailing newline.
    mid_text: bool,
}

impl<'w> Renderer<'w> {
    pub(crate) fn new(w: &'w mut dyn Write, json: bool, quiet: bool) -> Self {
        Self {
            w,
            json,
            quiet,
            mid_text: false,
        }
    }

    /// Writes one line, ending streamed text first.
    pub(crate) fn line(&mut self, text: &str) -> io::Result<()> {
        if self.mid_text {
            writeln!(self.w)?;
            self.mid_text = false;
        }
        writeln!(self.w, "{text}")
    }

    /// Renders one event.
    pub(crate) fn event(&mut self, ev: &Event) -> io::Result<()> {
        if self.json {
            let line = serde_json::to_string(ev).map_err(io::Error::other)?;
            return writeln!(self.w, "{line}");
        }
        if self.quiet {
            return self.quiet(ev);
        }
        let msg = ev.message.as_deref().unwrap_or("");
        let step = ev.step.unwrap_or(0);
        match ev.kind {
            EventKind::TaskStatus => self.status(ev),
            EventKind::StepStarted => self.line(&format!("▸ Step {step}: {msg}")),
            EventKind::AttemptStarted => {
                self.line(&format!("  agent {}", ev.agent.as_deref().unwrap_or("")))
            }
            EventKind::Agent => match &ev.runtime {
                Some(r) => self.agent(&r.body),
                None => Ok(()),
            },
            EventKind::VerifyStarted => self.line(&format!("  ▶ verify  {msg}")),
            EventKind::VerifyFinished => match &ev.verify {
                Some(v) => self.line(&format!(
                    "  {} verification {}",
                    if v.passed { "✓" } else { "✗" },
                    v.summary()
                )),
                None => Ok(()),
            },
            EventKind::AttemptEnded => {
                if ev.status.as_deref() == Some(AttemptStatus::Succeeded.as_str()) {
                    Ok(())
                } else {
                    self.line(&format!(
                        "  agent {} stopped: {msg}",
                        ev.agent.as_deref().unwrap_or("")
                    ))
                }
            }
            EventKind::StepFinished => {
                if ev.status.as_deref() == Some(StepStatus::Verified.as_str()) {
                    self.line(&format!("  ✓ step {step} done ({})", short_sha(msg)))
                } else {
                    self.line(&format!("  ✗ step {step} failed: {msg}"))
                }
            }
            EventKind::Notice => self.line(&format!("  · {msg}")),
            EventKind::ApprovalRequested => self.approval(ev, true),
            EventKind::ApprovalDecided => self.approval(ev, false),
            EventKind::ReviewStarted => self.line(&format!(
                "  ◇ review by {} ({msg})",
                ev.agent.as_deref().unwrap_or("")
            )),
            EventKind::ReviewFinished => self.review(ev),
            EventKind::CouncilStarted => self.line(&format!(
                "  ◇ plan critique by {} ({msg})",
                ev.agent.as_deref().unwrap_or("")
            )),
            EventKind::CouncilFinished => self.council(ev),
            EventKind::ArbitrationStarted => self.line(&format!(
                "  ◇ arbiter {} rules on {msg}",
                ev.agent.as_deref().unwrap_or("")
            )),
            EventKind::ArbitrationFinished => self.arbitration(ev),
            EventKind::Stagnated => self.stagnated(ev),
            EventKind::StepIntegrated => self.integrated(ev),
            EventKind::AuditStarted => self.line(&format!(
                "◇ integration audit by {}",
                ev.agent.as_deref().unwrap_or("")
            )),
            EventKind::AuditFinished => self.audit(ev),
            EventKind::ChefAction => self.chef(ev),
            EventKind::DeferredResumed | EventKind::DeferredFinished => self.deferred(ev),
        }
    }

    /// A deferred request's turn (R7.2): starting, and how it ended.
    fn deferred(&mut self, ev: &Event) -> io::Result<()> {
        let (id, summary) = ev
            .approval
            .as_ref()
            .map_or((0, ""), |a| (a.id, a.summary.as_str()));
        let msg = sanitize(ev.message.as_deref().unwrap_or(""));
        let status = ev.status.as_deref().unwrap_or("");
        if ev.kind == EventKind::DeferredResumed {
            return self.line(&format!(
                "▸ Deferred request {id}: {} ({}, {status} session)",
                sanitize(summary),
                ev.agent.as_deref().unwrap_or("")
            ));
        }
        match status {
            "committed" => self.line(&format!("  ✓ deferred request {id} done ({msg})")),
            "cancelled" => self.line(&format!("  ✖ deferred request {id} cancelled")),
            _ => self.line(&format!("  ✗ deferred request {id} failed: {msg}")),
        }
    }

    /// What Chef did to the task and why (D-046).
    fn chef(&mut self, ev: &Event) -> io::Result<()> {
        let tool = ev.status.as_deref().unwrap_or("");
        let msg = sanitize(ev.message.as_deref().unwrap_or(""));
        self.line(&format!("◉ chef {tool}: {msg}"))
    }

    /// The integration audit's outcome.
    fn audit(&mut self, ev: &Event) -> io::Result<()> {
        let msg = sanitize(ev.message.as_deref().unwrap_or(""));
        match ev.status.as_deref().unwrap_or("") {
            "clean" => self.line(&format!("◇ integration audit: no blockers ({msg})")),
            "fixing" => self.line(&format!("! integration audit: {msg}")),
            _ => self.line(&format!("◇ integration audit: {msg}")),
        }
    }

    /// The merge queue's verdict on a `team` step.
    fn integrated(&mut self, ev: &Event) -> io::Result<()> {
        let step = ev.step.unwrap_or(0);
        let msg = sanitize(ev.message.as_deref().unwrap_or(""));
        match ev.status.as_deref().unwrap_or("") {
            "integrated" => self.line(&format!("  ⇢ step {step} integrated ({msg})")),
            "conflict" => self.line(&format!("  ! step {step} conflicts in {msg}; sent back")),
            _ => self.line(&format!(
                "  ! step {step} fails verification on the integrated work ({msg}); sent back"
            )),
        }
    }

    /// Quiet still shows what needs the user: the outcome, and the requests that wait
    /// for them with their decisions.
    fn quiet(&mut self, ev: &Event) -> io::Result<()> {
        // Quiet still shows what needs the user: the outcome, and the requests that
        // wait for them with their decisions.
        match ev.kind {
            EventKind::TaskStatus => self.status(ev),
            EventKind::ApprovalRequested => self.approval(ev, true),
            EventKind::ApprovalDecided => self.approval(ev, false),
            // A review that leaves findings matters to the user even in quiet mode.
            EventKind::ReviewFinished if ev.status.as_deref() == Some("findings") => {
                self.review(ev)
            }
            EventKind::CouncilFinished if ev.status.as_deref() == Some("findings") => {
                self.council(ev)
            }
            EventKind::ArbitrationFinished if ev.status.as_deref() == Some("ruled") => {
                self.arbitration(ev)
            }
            EventKind::Stagnated => self.stagnated(ev),
            // What Chef decided for the user matters even in quiet mode.
            EventKind::ChefAction => self.chef(ev),
            // The outcome of what the user approved matters even in quiet mode.
            EventKind::DeferredFinished => self.deferred(ev),
            EventKind::AuditFinished if ev.status.as_deref() == Some("fixing") => self.audit(ev),
            EventKind::AuditStarted
            | EventKind::AuditFinished
            | EventKind::DeferredResumed
            | EventKind::StepIntegrated
            | EventKind::ReviewStarted
            | EventKind::ReviewFinished
            | EventKind::CouncilStarted
            | EventKind::CouncilFinished
            | EventKind::ArbitrationStarted
            | EventKind::ArbitrationFinished
            | EventKind::StepStarted
            | EventKind::AttemptStarted
            | EventKind::Agent
            | EventKind::VerifyStarted
            | EventKind::VerifyFinished
            | EventKind::AttemptEnded
            | EventKind::StepFinished
            | EventKind::Notice => Ok(()),
        }
    }

    /// A step that stopped making progress.
    fn stagnated(&mut self, ev: &Event) -> io::Result<()> {
        self.line(&format!(
            "  ! step {} stagnated: {}",
            ev.step.unwrap_or(0),
            sanitize(ev.message.as_deref().unwrap_or(""))
        ))
    }

    /// The plan council's outcome.
    fn council(&mut self, ev: &Event) -> io::Result<()> {
        let msg = ev.message.as_deref().unwrap_or("");
        match ev.status.as_deref().unwrap_or("") {
            "locked" => self.line("  ◇ plan council: no blockers or majors"),
            "skipped" => self.line(&format!("  ◇ plan council skipped: {msg}")),
            _ => self.line(&format!("  ◇ plan council: {}", sanitize(msg))),
        }
    }

    /// The arbiter's rulings, or why there were none.
    fn arbitration(&mut self, ev: &Event) -> io::Result<()> {
        let msg = ev.message.as_deref().unwrap_or("");
        match ev.status.as_deref().unwrap_or("") {
            "skipped" => self.line(&format!("  ◇ arbitration skipped: {msg}")),
            _ => self.line(&format!("  ◇ arbiter: {}", sanitize(msg))),
        }
    }

    /// A review's outcome: clean, its findings, or why it was skipped.
    fn review(&mut self, ev: &Event) -> io::Result<()> {
        let msg = ev.message.as_deref().unwrap_or("");
        match ev.status.as_deref().unwrap_or("") {
            "clean" => self.line("  ◇ review: no blockers or majors"),
            "skipped" => self.line(&format!("  ◇ review skipped: {msg}")),
            _ => self.line(&format!("  ◇ review: {}", sanitize(msg))),
        }
    }

    /// A request (with the commands that settle it) or its decision.
    fn approval(&mut self, ev: &Event, requested: bool) -> io::Result<()> {
        let Some(a) = &ev.approval else {
            return Ok(());
        };
        if requested {
            // Every line of a multi-line command stays visible: a person approves
            // exactly what runs.
            let what = sanitize(&what(a)).trim_end().replace('\n', "\n      ");
            self.line(&format!("  ? #{} {} {what}", a.id, a.agent))?;
            return if a.kind == ApprovalKind::Question {
                self.line(&format!("    answer: openchef answer {} \"…\"", a.id))
            } else {
                self.line(&format!(
                    "    allow: openchef approve {0}   deny: openchef deny {0}",
                    a.id
                ))
            };
        }
        let mut line = format!("  · #{} {}", a.id, a.status);
        if let Some(by) = a.decided_by.filter(|b| *b != DecidedBy::User) {
            line = format!("{line} ({by})");
        }
        if a.kind == ApprovalKind::Question && a.status == ApprovalStatus::Answered {
            line = format!(
                "{line}: {}",
                first_line(a.answer.as_deref().unwrap_or(""), 80)
            );
        }
        self.line(&line)
    }

    fn status(&mut self, ev: &Event) -> io::Result<()> {
        let msg = ev.message.as_deref().unwrap_or("");
        match ev.status.as_deref().unwrap_or("") {
            "running" if !msg.is_empty() && msg != "created" => {
                self.line(&format!("◆ running ({msg})"))
            }
            "running" => Ok(()),
            "done" => self.line("✔ done"),
            "awaiting_approval" if !msg.is_empty() => self.line(&format!("⏸ {msg}")),
            "waiting_quota" => self.line(&format!("⏸ waiting for quota: {msg}")),
            "needs_attention" => self.line(&format!("! needs attention: {msg}")),
            "failed" => self.line(&format!("✖ failed: {msg}")),
            "cancelled" => self.line("✖ cancelled"),
            other => self.line(&format!("◆ {other}")),
        }
    }

    fn agent(&mut self, body: &EventBody) -> io::Result<()> {
        match body {
            EventBody::Text(t) if !t.is_empty() => {
                let mut text = sanitize(t);
                if !self.mid_text {
                    text.insert_str(0, "  ");
                }
                let text = text.replace('\n', "\n  ");
                self.w.write_all(text.as_bytes())?;
                self.mid_text = !t.ends_with('\n');
                Ok(())
            }
            EventBody::ToolCall(tc) => self.line(&format!("  ● {}  {}", tc.name, tool_summary(tc))),
            EventBody::ToolResult(r) if r.is_error => {
                self.line(&format!("    ⎿ error: {}", first_line(&r.output, 120)))
            }
            EventBody::Quota(q) if q.exhausted => self.line("  · quota exhausted"),
            EventBody::TurnFailed(f) => self.line(&format!(
                "  · turn ended: {} {}",
                f.kind.as_str(),
                first_line(&f.message, 120)
            )),
            EventBody::Text(_)
            | EventBody::ToolResult(_)
            | EventBody::Quota(_)
            | EventBody::TurnCompleted(_) => Ok(()),
        }
    }

    /// Ends streamed text so the shell prompt starts on its own line.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if self.mid_text {
            writeln!(self.w)?;
            self.mid_text = false;
        }
        Ok(())
    }
}

/// A request as one reads it: the tool and its argument, or the question.
pub(crate) fn what(a: &Approval) -> String {
    if a.kind == ApprovalKind::Question {
        let mut s = format!("asks: {}", a.summary);
        if !a.options.is_empty() {
            s = format!("{s} ({})", a.options.join(", "));
        }
        return s;
    }
    match &a.tool {
        Some(tool) => format!("{tool}: {}", a.summary),
        None => a.summary.clone(),
    }
}

/// Drops control characters other than newline and tab from agent text, so output
/// prompted by repository content cannot drive the terminal (ANSI/OSC escapes).
pub(crate) fn sanitize(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            c == '\n'
                || c == '\t'
                || !(c < '\u{20}' || c == '\u{7f}' || ('\u{80}'..'\u{a0}').contains(&c))
        })
        .collect()
}

/// The most telling argument of a tool call: the command for Bash, the path for file
/// tools.
fn tool_summary(tc: &ToolCall) -> String {
    ["command", "file_path", "path", "pattern", "url", "query"]
        .iter()
        .find_map(|k| tc.input[*k].as_str().filter(|v| !v.is_empty()))
        .map_or_else(String::new, |v| first_line(v, 100))
}

/// The first line, sanitized and cut to `limit` characters.
pub(crate) fn first_line(s: &str, limit: usize) -> String {
    let clean = sanitize(s.trim());
    let line = clean.lines().next().unwrap_or("");
    if line.chars().count() > limit {
        let cut: String = line.chars().take(limit - 1).collect();
        format!("{cut}…")
    } else {
        line.to_owned()
    }
}

/// Shortens the commit at the start of `s` and keeps any note after it.
pub(crate) fn short_sha(s: &str) -> String {
    let (sha, rest) = s.split_once(' ').map_or((s, None), |(a, b)| (a, Some(b)));
    let sha = sha.get(..12).unwrap_or(sha);
    rest.map_or_else(|| sha.to_owned(), |r| format!("{sha} {r}"))
}

/// An age for tables.
pub(crate) fn since(t: OffsetDateTime, now: OffsetDateTime) -> String {
    let d = now - t;
    if d < time::Duration::minutes(1) {
        "just now".to_owned()
    } else if d < time::Duration::hours(1) {
        format!("{}m ago", d.whole_minutes())
    } else if d < time::Duration::hours(48) {
        format!("{}h ago", d.whole_hours())
    } else {
        format!("{}d ago", d.whole_days())
    }
}

#[cfg(test)]
mod tests {
    use openchef_core::TaskId;
    use openchef_engine::{Event, EventKind};
    use openchef_runtime::{EventBody, ToolCall};
    use serde_json::json;
    use time::OffsetDateTime;

    use super::{Renderer, first_line, sanitize, short_sha, since};

    fn ev(kind: EventKind) -> Event {
        Event::new(
            &"k3m9x2q7ab"
                .parse::<TaskId>()
                .unwrap_or_else(|_| unreachable!()),
            OffsetDateTime::UNIX_EPOCH,
            kind,
        )
    }

    fn agent(body: EventBody) -> Event {
        let mut e = ev(EventKind::Agent);
        e.runtime = Some(openchef_runtime::Event {
            at: OffsetDateTime::UNIX_EPOCH,
            body,
        });
        e
    }

    fn render(events: &[Event], quiet: bool) -> String {
        let mut out = Vec::new();
        let mut r = Renderer::new(&mut out, false, quiet);
        for e in events {
            r.event(e).unwrap_or(());
        }
        r.finish().unwrap_or(());
        String::from_utf8(out).unwrap_or_default()
    }

    #[test]
    fn renders_a_run() {
        let mut step = ev(EventKind::StepStarted);
        step.step = Some(1);
        step.message = Some("add out.txt".into());
        let mut finished = ev(EventKind::StepFinished);
        finished.step = Some(1);
        finished.status = Some("verified".into());
        finished.message = Some("0123456789abcdef0123".into());
        let mut done = ev(EventKind::TaskStatus);
        done.status = Some("done".into());
        let call = ToolCall {
            id: "c".into(),
            name: "Bash".into(),
            input: json!({"command": "go test ./..."}),
            signature: String::new(),
        };
        let events = [
            step,
            agent(EventBody::Text("Adding".into())),
            agent(EventBody::Text(" the file.\x1b]52;c;evil\x07".into())),
            agent(EventBody::ToolCall(call)),
            finished,
            done,
        ];
        let out = render(&events, false);
        assert_eq!(
            out,
            "▸ Step 1: add out.txt\n  Adding the file.]52;c;evil\n  ● Bash  go test ./...\n  ✓ step 1 done (0123456789ab)\n✔ done\n"
        );
        assert_eq!(
            render(&events, true),
            "✔ done\n",
            "quiet shows only the outcome"
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(sanitize("a\x1b[31mb\tc\n"), "a[31mb\tc\n");
        assert_eq!(first_line("  one\ntwo", 10), "one");
        assert_eq!(first_line("abcdefghijkl", 5), "abcd…");
        assert_eq!(
            short_sha("0123456789abcdef (found after a restart)"),
            "0123456789ab (found after a restart)"
        );
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::days(10);
        assert_eq!(since(now - time::Duration::seconds(5), now), "just now");
        assert_eq!(since(now - time::Duration::minutes(5), now), "5m ago");
        assert_eq!(since(now - time::Duration::hours(3), now), "3h ago");
        assert_eq!(since(now - time::Duration::days(3), now), "3d ago");
    }
}
