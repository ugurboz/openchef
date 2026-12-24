//! Chef's messages: the Markdown agents write in a chat, drawn instead of its marks.
//! `` `code` ``, `**bold**`, `# headings` and fenced blocks; anything else stays as it is.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::chat::{Cell, wrap_cells};
use crate::view::{emphasised, spans_of};

const CODE: Style = Style::new().fg(Color::Cyan);

/// `text` in rows of at most `width` characters. A fenced block keeps its spaces and
/// line breaks; its fences go.
#[must_use]
pub(crate) fn rows(text: &str, width: usize) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let mut out: Vec<Vec<Cell>> = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if fenced {
            let cells: Vec<Cell> = line
                .replace('\t', "    ")
                .chars()
                .map(|c| (c, CODE))
                .collect();
            if cells.is_empty() {
                out.push(Vec::new());
            }
            out.extend(cells.chunks(width).map(<[Cell]>::to_vec));
        } else {
            out.extend(wrap_cells(&styled(line), width));
        }
    }
    if out.is_empty() {
        out.push(Vec::new());
    }
    out.iter().map(|r| spans_of(r)).collect()
}

/// A line outside a fence without its marks, each character with its style.
fn styled(line: &str) -> Vec<Cell> {
    let marks = line.chars().take_while(|c| *c == '#').count();
    if let Some(title) = line[marks..]
        .strip_prefix(' ')
        .filter(|_| (1..=6).contains(&marks))
    {
        return emphasised(&code(title))
            .into_iter()
            .map(|(c, s)| (c, s.add_modifier(Modifier::BOLD)))
            .collect();
    }
    emphasised(&code(line))
}

/// Text between two backticks is code; a backtick alone is text.
fn code(line: &str) -> Vec<Cell> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some((before, after)) = rest.split_once('`') {
        let Some((inside, next)) = after.split_once('`').filter(|(i, _)| !i.is_empty()) else {
            break;
        };
        out.extend(before.chars().map(|c| (c, Style::default())));
        out.extend(inside.chars().map(|c| (c, CODE)));
        rest = next;
    }
    out.extend(rest.chars().map(|c| (c, Style::default())));
    out
}

#[cfg(test)]
mod tests {
    use ratatui::style::Modifier;

    use super::{CODE, rows};

    fn text(rows: &[Vec<ratatui::text::Span<'static>>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn marks_become_styles() {
        let r = rows("merged into `main` and **done**", 80);
        assert_eq!(text(&r), ["merged into main and done"]);
        let of = |t: &str| r[0].iter().find(|s| s.content == t).unwrap().style;
        assert_eq!(of("main"), CODE);
        assert!(of("done").add_modifier.contains(Modifier::BOLD));
        let r = rows("## What changed", 80);
        assert_eq!(text(&r), ["What changed"]);
        assert!(r[0][0].style.add_modifier.contains(Modifier::BOLD));
        let r = rows("**run `make`** now", 80);
        assert_eq!(text(&r), ["run make now"]);
    }

    #[test]
    fn marks_that_mark_nothing_stay() {
        for t in [
            "a ` b",
            "2**3**4",
            "#5 is open",
            "``",
            "* x",
            "price: 5 * 3 * 2",
        ] {
            assert_eq!(text(&rows(t, 80)), [t]);
        }
    }

    #[test]
    fn a_fenced_block_keeps_its_spaces() {
        let t = "So:\n```python\ndef f():\n    return `1`\n\n\tx\n```\nDone.";
        assert_eq!(
            text(&rows(t, 80)),
            ["So:", "def f():", "    return `1`", "", "    x", "Done."]
        );
        assert_eq!(text(&rows("```\nabcdef\n```", 4)), ["abcd", "ef"]);
        assert_eq!(text(&rows("", 4)), [""]);
    }

    #[test]
    fn code_wraps_with_the_text_around_it() {
        let r = rows("- run `make all` in `src`", 12);
        assert_eq!(text(&r), ["- run make", "  all in src"]);
    }
}
