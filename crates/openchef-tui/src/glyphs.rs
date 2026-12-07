//! The glyph sets (R6.6, D-058): the views draw R6.7's Unicode glyphs; in a console
//! whose font lacks them (conhost's Consolas) the drawn screen swaps each one for a
//! glyph Consolas has, one cell wide, so no state shows as a box or overlaps its
//! neighbour, and states stay distinct without colour.

use openchef_config::GlyphChoice;
use ratatui::buffer::Buffer;

use crate::keys::Platform;

/// The glyphs the screen is drawn with.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Glyphs {
    /// R6.7's look.
    #[default]
    Unicode,
    /// Only code points Consolas covers.
    Console,
}

/// Every glyph the views draw that Consolas lacks, and the glyph the console set draws
/// instead. The views' other glyphs (`● ○ • · › ▸ ─ │ ╭ ╮ ┴ ┄ █ ░ ← → ↑ ↓ … —`) are
/// in Consolas and stay.
pub const TABLE: &[(char, char)] = &[
    // Permission modes (footer).
    ('⏵', '►'),
    ('⏸', '‖'),
    ('⊘', 'ø'),
    // Sandbox mode (footer, D-067).
    ('▣', '■'),
    // Task states, verification, steps and requests.
    ('✓', '√'),
    ('✔', '√'),
    ('✗', '×'),
    ('✖', '×'),
    ('⚠', '!'),
    // The chosen option in a request's box (D-056).
    ('❯', '›'),
    // Runtime marks.
    ('✻', '*'),
    ('◆', '♦'),
    // Chef, the current stage and the logo.
    ('◉', '◙'),
    // Transcript markers.
    ('◇', '◊'),
    ('▶', '►'),
    ('⎿', '└'),
    ('⇢', '→'),
    // Quota resets.
    ('↻', '→'),
];

/// The glyphs that tell states apart in one place on the screen; each group stays
/// distinct in both sets.
pub const STATES: &[(&str, &[char])] = &[
    ("task status", &['●', '✓', '⏸', '!', '✗', '○']),
    ("runtime", &['✻', '◆', '●', '•']),
    ("permission mode", &['⏵', '⏸', '⊘']),
    ("transcript status", &['◆', '✔', '⏸', '!', '✖']),
    ("verification", &['▶', '✓', '✗']),
    ("stage tree", &['●', '◉', '○', '·']),
    (
        "transcript marker",
        &['▸', '◇', '◉', '⇢', '⎿', '●', '·', '?'],
    ),
    ("quota", &['█', '░', '↻', '⏸', '◉']),
];

impl Glyphs {
    /// The glyph this set draws for the views' glyph `c`.
    #[must_use]
    pub fn glyph(self, c: char) -> char {
        match self {
            Self::Unicode => c,
            Self::Console => TABLE
                .iter()
                .find(|(from, _)| *from == c)
                .map_or(c, |(_, to)| *to),
        }
    }

    /// Swaps the glyphs of a drawn screen for this set's.
    pub fn apply(self, buf: &mut Buffer) {
        if self == Self::Unicode {
            return;
        }
        for cell in &mut buf.content {
            let mut chars = cell.symbol().chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                let to = self.glyph(c);
                if to != c {
                    cell.set_char(to);
                }
            }
        }
    }
}

/// The glyph set for `[tui] glyphs` on `platform` with the environment `env`: `auto` is
/// Unicode on macOS and Linux, in Windows Terminal (`WT_SESSION`) and in VS Code
/// (`TERM_PROGRAM=vscode`), and the console set elsewhere on Windows (conhost).
#[must_use]
pub fn resolve(
    choice: GlyphChoice,
    platform: Platform,
    env: impl Fn(&str) -> Option<String>,
) -> Glyphs {
    match choice {
        GlyphChoice::Unicode => Glyphs::Unicode,
        GlyphChoice::Console => Glyphs::Console,
        GlyphChoice::Auto => match platform {
            Platform::Unix => Glyphs::Unicode,
            Platform::Windows => {
                let terminal = env("WT_SESSION").is_some_and(|v| !v.is_empty())
                    || env("TERM_PROGRAM").is_some_and(|v| v == "vscode");
                if terminal {
                    Glyphs::Unicode
                } else {
                    Glyphs::Console
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use openchef_config::GlyphChoice;

    use ratatui::text::Span;

    use super::{Glyphs, Platform, STATES, TABLE, resolve};

    /// The views' glyphs that Consolas has and both sets keep (see [`TABLE`]).
    const KEPT: &str = "●○•·›▸─│╭╮┴┄█░←→↑↓…—?!";

    /// Every glyph either set draws for a state.
    fn every_glyph(set: Glyphs) -> Vec<char> {
        STATES
            .iter()
            .flat_map(|(_, cs)| cs.iter())
            .chain(TABLE.iter().map(|(from, _)| from))
            .copied()
            .chain(KEPT.chars())
            .map(|c| set.glyph(c))
            .collect()
    }

    /// The code points of `tests/data/consolas.txt`.
    fn consolas() -> Vec<(u32, u32)> {
        include_str!("../tests/data/consolas.txt")
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let (a, b) = l.trim().split_once('-').unwrap_or((l.trim(), l.trim()));
                let hex =
                    |s: &str| u32::from_str_radix(s, 16).unwrap_or_else(|e| panic!("{l}: {e}"));
                (hex(a), hex(b))
            })
            .collect()
    }

    #[test]
    fn every_glyph_is_one_cell() {
        for set in [Glyphs::Unicode, Glyphs::Console] {
            for c in every_glyph(set) {
                assert_eq!(Span::raw(c.to_string()).width(), 1, "{set:?} {c}");
            }
        }
    }

    #[test]
    fn the_console_set_uses_only_consolas() {
        let ranges = consolas();
        for c in every_glyph(Glyphs::Console) {
            let n = u32::from(c);
            assert!(
                ranges.iter().any(|(a, b)| (*a..=*b).contains(&n)),
                "{c} (U+{n:04X}) is not in Consolas"
            );
        }
    }

    #[test]
    fn states_stay_distinct_in_both_sets() {
        for set in [Glyphs::Unicode, Glyphs::Console] {
            for (place, glyphs) in STATES {
                let mut drawn: Vec<char> = glyphs.iter().map(|c| set.glyph(*c)).collect();
                drawn.sort_unstable();
                drawn.dedup();
                assert_eq!(drawn.len(), glyphs.len(), "{set:?}: {place} {glyphs:?}");
            }
        }
    }

    fn env(vars: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn auto_is_unicode_except_in_a_windows_console() {
        let auto = GlyphChoice::Auto;
        assert_eq!(resolve(auto, Platform::Unix, env(&[])), Glyphs::Unicode);
        assert_eq!(
            resolve(auto, Platform::Windows, env(&[("WT_SESSION", "1b6c-…")])),
            Glyphs::Unicode,
            "Windows Terminal"
        );
        assert_eq!(
            resolve(auto, Platform::Windows, env(&[("TERM_PROGRAM", "vscode")])),
            Glyphs::Unicode,
            "VS Code"
        );
        assert_eq!(
            resolve(auto, Platform::Windows, env(&[])),
            Glyphs::Console,
            "conhost"
        );
        assert_eq!(
            resolve(auto, Platform::Windows, env(&[("WT_SESSION", "")])),
            Glyphs::Console
        );
        assert_eq!(
            resolve(GlyphChoice::Console, Platform::Unix, env(&[])),
            Glyphs::Console,
            "the configuration wins"
        );
        assert_eq!(
            resolve(GlyphChoice::Unicode, Platform::Windows, env(&[])),
            Glyphs::Unicode
        );
    }
}
