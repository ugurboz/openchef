//! The right column's contents (R6.7b, D-045): quota per pool, the stage tree of one
//! task, and the lines under each task in the list. Pure functions of the state.

use openchef_api::{PoolQuota, TaskDetail, TaskWire};
use openchef_quota::{Health, Source, headroom};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use time::OffsetDateTime;

use crate::tree::{self, NODES, Node};

/// The one accent and the dim colour of the frame.
const ACCENT: Color = crate::view::ACCENT;
const DIM: Color = Color::DarkGray;

/// A countdown to `at`: `42m`, `1h42m`, `3d`; empty without a clock or a time.
#[must_use]
pub fn countdown(now: Option<OffsetDateTime>, at: Option<OffsetDateTime>) -> String {
    let (Some(now), Some(at)) = (now, at) else {
        return String::new();
    };
    let secs = (at - now).whole_seconds().max(0);
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3_600, secs % 3_600 / 60);
    if days > 0 {
        format!("{days}d")
    } else if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else {
        format!("{minutes}m")
    }
}

/// Reads an RFC 3339 time the API sends as text.
fn parse_time(text: Option<&str>) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text?, &time::format_description::well_known::Rfc3339).ok()
}

/// A window's label, at most two columns so a space always parts it from the bar:
/// `5h`, `7d`, a length (`1d`, `9h`), `mo` from four weeks up (Codex Plus reports a
/// 30-day window), or the first letters of an unknown window without a length.
fn window_label(w: &openchef_quota::Window) -> String {
    const HOUR: u64 = 3600;
    const DAY: u64 = 24 * HOUR;
    match (w.name.as_str(), w.duration.map(|d| d.as_secs())) {
        ("five_hour", _) => "5h".to_owned(),
        ("weekly" | "seven_day", _) => "7d".to_owned(),
        (_, Some(s)) if s >= 28 * DAY => "mo".to_owned(),
        (_, Some(s)) if (DAY..10 * DAY).contains(&s) => format!("{}d", s / DAY),
        (_, Some(s)) if (HOUR..10 * HOUR).contains(&s) => format!("{}h", s / HOUR),
        (name, _) => name.chars().take(2).collect(),
    }
}

fn usage_style(used: f64) -> Style {
    if used >= 0.9 {
        Style::new().fg(Color::Red)
    } else if used >= 0.7 {
        Style::new().fg(crate::view::WARN)
    } else {
        Style::new()
    }
}

/// A 10-cell bar of `used` in `[0, 1]`; free cells in the last `reserve` share are `▒`.
fn bar(used: f64, reserve: f64) -> Vec<Span<'static>> {
    let tenths = used.clamp(0.0, 1.0) * 10.0;
    let filled = (0..10u8).filter(|i| f64::from(*i) + 0.5 <= tenths).count();
    let kept_from = (1.0 - reserve.clamp(0.0, 1.0)) * 10.0;
    let kept = (0..10u8)
        .filter(|i| f64::from(*i) + 0.5 > kept_from)
        .count();
    let free = 10 - filled.min(10);
    let reserved = kept.min(free);
    vec![
        Span::styled("█".repeat(filled), usage_style(used)),
        Span::styled("░".repeat(free - reserved), Style::new().fg(DIM)),
        Span::styled("▒".repeat(reserved), Style::new().fg(ACCENT)),
    ]
}

/// Lines of one pool: one per window, the pool name on the first; `◉` marks the pool
/// Chef works on (D-046). Its reserve (R7.C1b) ends the bar in `▒` cells, and a line
/// says so once the pool is down to it (#145).
#[must_use]
pub fn quota_lines(p: &PoolQuota, now: Option<OffsetDateTime>, chef: bool) -> Vec<Line<'static>> {
    let name: String = p.state.pool.chars().take(7).collect();
    let mark = if chef { "◉" } else { " " };
    let reserve = p.reserve.unwrap_or(0.0);
    // Only cost estimates (L3) behind the numbers: they are approximate.
    let estimated =
        !p.state.sources.is_empty() && p.state.sources.iter().all(|s| *s == Source::Estimate);
    if p.state.windows.is_empty() {
        let what = if p.health == Health::Exhausted {
            format!("exhausted ↻ {}", countdown(now, p.reset_at))
        } else {
            "no data yet".to_owned()
        };
        return vec![Line::from(vec![
            Span::raw(format!("{mark}{name:<7} ")),
            Span::styled(what, Style::new().fg(DIM)),
        ])];
    }
    let mut lines = p
        .state
        .windows
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let (who, mark) = if i == 0 {
                (name.as_str(), mark)
            } else {
                ("", " ")
            };
            let value = format!("{:.0}%", w.utilization * 100.0);
            let percent = if estimated {
                format!(" {:>4}", format!("~{value}"))
            } else {
                format!(" {value:>4}")
            };
            let mut spans = vec![
                Span::raw(format!("{mark}{who:<7} ")),
                Span::styled(format!("{:<3}", window_label(w)), Style::new().fg(DIM)),
            ];
            spans.extend(bar(w.utilization, reserve));
            spans.push(Span::styled(percent, usage_style(w.utilization)));
            let reset = countdown(now, w.resets_at);
            if !reset.is_empty() {
                spans.push(Span::styled(format!(" ↻ {reset}"), Style::new().fg(DIM)));
            }
            Line::from(spans)
        })
        .collect::<Vec<_>>();
    // The router's test (R7.C1b); only the share is read, so the clock does not matter.
    let free = headroom(&p.state, now.unwrap_or(OffsetDateTime::UNIX_EPOCH)).0;
    if reserve > 0.0 && free <= reserve {
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(9)),
            Span::styled("reserved for Chef", Style::new().fg(ACCENT)),
        ]));
    }
    lines
}

/// The lines under a task in the list: one per running attempt, or the quota wait.
#[must_use]
pub fn task_lines(
    t: &TaskWire,
    detail: Option<&TaskDetail>,
    now: Option<OffsetDateTime>,
) -> Vec<Line<'static>> {
    if t.status == "waiting_quota" {
        let full = t
            .reason
            .as_deref()
            .is_some_and(|r| openchef_api::wait_label(r) != "waiting for quota");
        let when = countdown(now, parse_time(t.resume_at.as_deref()));
        let text = if full {
            // The router tries again every 30 s: there is no reset to count down to.
            "   ⏸ waiting for a free session".to_owned()
        } else if when.is_empty() {
            "   ⏸ waiting for quota".to_owned()
        } else {
            format!("   ⏸ quota · {when}")
        };
        return vec![Line::styled(
            text,
            Style::new()
                .fg(crate::view::WARN)
                .add_modifier(Modifier::BOLD),
        )];
    }
    if t.done_note().is_some() {
        let note = crate::transcript::first_line(t.reason.as_deref().unwrap_or_default(), 100);
        return vec![Line::styled(format!("   {note}"), crate::view::dim())];
    }
    let Some(d) = detail else {
        return Vec::new();
    };
    d.attempts
        .iter()
        .filter(|a| crate::agents::running(a))
        .map(|a| {
            let step = if a.step == 0 {
                "plan".to_owned()
            } else {
                format!("step {}", a.step)
            };
            let (glyph, style) = crate::view::runtime_mark(&a.runtime);
            let who = if a.runtime.is_empty() {
                a.agent.clone()
            } else {
                a.runtime.clone()
            };
            Line::from(vec![
                Span::styled(format!("   {step} {:<9} ", a.role), Style::new().fg(DIM)),
                Span::styled(glyph, style),
                Span::styled(format!(" {who}"), Style::new().fg(DIM)),
            ])
        })
        .collect()
}

/// Column of each node, in heap order, on a 31-column grid.
fn column(node: usize) -> usize {
    let level = (node + 1).ilog2();
    let first = (1usize << level) - 1;
    let j = node - first;
    (2 * j + 1) * (32 >> (level + 1)) - 1
}

fn node_span(n: Node, pulse: bool) -> Span<'static> {
    match n {
        Node::Done => Span::styled("●", Style::new().fg(ACCENT)),
        Node::Current if pulse => {
            Span::styled("◉", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))
        }
        Node::Current => Span::styled("◉", Style::new().add_modifier(Modifier::BOLD)),
        Node::Todo => Span::styled("○", Style::new().fg(DIM)),
        Node::Skipped => Span::styled("·", Style::new().fg(DIM)),
    }
}

/// The tree as seven lines (`● ◉ ○ ·` joined by `╭─┴─╮`); `pulse` alternates the
/// current node's colour while agents work.
#[must_use]
pub fn tree_lines(nodes: &[Node; NODES], pulse: bool) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for level in 0..4u32 {
        let first = (1usize << level) - 1;
        let count = 1usize << level;
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut at = 0;
        for (node, state) in nodes.iter().enumerate().skip(first).take(count) {
            let col = column(node);
            spans.push(Span::raw(" ".repeat(col - at)));
            spans.push(node_span(*state, pulse));
            at = col + 1;
        }
        lines.push(Line::from(spans));
        if level == 3 {
            break;
        }
        let half = 32 >> (level + 2);
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut at = 0;
        for node in first..first + count {
            let p = column(node);
            let edge = |child: usize| {
                if nodes[child] == Node::Done {
                    Style::new().fg(ACCENT)
                } else {
                    Style::new().fg(DIM)
                }
            };
            let (left, right) = (edge(2 * node + 1), edge(2 * node + 2));
            spans.push(Span::raw(" ".repeat(p - half - at)));
            spans.push(Span::styled(format!("╭{}", "─".repeat(half - 1)), left));
            spans.push(Span::styled("┴", Style::new().fg(DIM)));
            spans.push(Span::styled(format!("{}╮", "─".repeat(half - 1)), right));
            at = p + half + 1;
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// The tree with its caption: the current path and `N of 15 done`.
#[must_use]
pub fn stage_lines(d: &TaskDetail, pulse: bool) -> Vec<Line<'static>> {
    let nodes = tree::stages(d);
    let mut lines: Vec<Line<'static>> = tree_lines(&nodes, pulse)
        .into_iter()
        .map(|l| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(l.spans);
            Line::from(spans)
        })
        .collect();
    let names = tree::path(&nodes);
    let caption = if names.len() > 1 {
        // The root is always the task: start below it to fit the column.
        Line::from(vec![
            Span::styled(" ◉ ", Style::new().fg(ACCENT)),
            Span::raw(crate::transcript::first_line(&names[1..].join(" › "), 32)),
        ])
    } else if tree::finished(&nodes) == NODES {
        Line::from(vec![
            Span::styled(" ● ", Style::new().fg(ACCENT)),
            Span::raw("done"),
        ])
    } else {
        Line::styled(" ○ stopped", Style::new().fg(DIM))
    };
    lines.push(caption);
    lines.push(Line::styled(
        format!(" {} of {NODES} done", tree::finished(&nodes)),
        Style::new().fg(DIM),
    ));
    lines
}
