//! Small text helpers shared by the CLI and the TUI: agent text is untrusted, so
//! anything shown on a terminal goes through [`sanitize`] first.

fn is_control(c: char) -> bool {
    c < '\u{20}' || c == '\u{7f}' || ('\u{80}'..'\u{a0}').contains(&c)
}

/// Drops control characters a terminal would act on (ANSI/OSC escapes), newline
/// included. Tab stays.
#[must_use]
pub fn sanitize(s: &str) -> String {
    s.chars().filter(|&c| c == '\t' || !is_control(c)).collect()
}

/// Like [`sanitize`], but keeps newlines, for text printed over several lines.
#[must_use]
pub fn sanitize_multiline(s: &str) -> String {
    s.chars()
        .filter(|&c| c == '\n' || c == '\t' || !is_control(c))
        .collect()
}

/// `: <why>` after the name of a stop, or nothing when `told`, the reason shown last, is
/// the same: an agent, its step and its task stop for one reason, and each event has it.
pub fn reason(told: &mut String, why: &str) -> String {
    if why.is_empty() || told == why {
        return String::new();
    }
    why.clone_into(told);
    format!(": {why}")
}

/// The first line, sanitized and cut to `limit` characters.
#[must_use]
pub fn first_line(s: &str, limit: usize) -> String {
    let line = s.trim().lines().next().unwrap_or("");
    let clean = sanitize(line);
    if clean.chars().count() > limit {
        let cut: String = clean.chars().take(limit.saturating_sub(1)).collect();
        format!("{cut}…")
    } else {
        clean
    }
}

/// Shortens the commit at the start of `s` and keeps any note after it.
#[must_use]
pub fn short_sha(s: &str) -> String {
    let (sha, rest) = s.split_once(' ').map_or((s, None), |(a, b)| (a, Some(b)));
    let sha = sha.get(..12).unwrap_or(sha);
    rest.map_or_else(|| sha.to_owned(), |r| format!("{sha} {r}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_drops_escapes() {
        assert_eq!(sanitize("a\x1b[31mb\tc\n"), "a[31mb\tc");
        assert_eq!(sanitize_multiline("a\x1b[31mb\tc\n"), "a[31mb\tc\n");
    }

    #[test]
    fn first_line_cuts_and_cleans() {
        assert_eq!(first_line("  one\ntwo", 10), "one");
        assert_eq!(first_line("abcdefghijkl", 5), "abcd…");
        assert_eq!(first_line("a\x1b[1mb\r\nc", 10), "a[1mb");
        assert_eq!(first_line("abc", 0), "…");
    }

    #[test]
    fn short_sha_keeps_the_note() {
        assert_eq!(
            short_sha("0123456789abcdef (found after a restart)"),
            "0123456789ab (found after a restart)"
        );
        assert_eq!(short_sha("abc"), "abc");
    }
}
