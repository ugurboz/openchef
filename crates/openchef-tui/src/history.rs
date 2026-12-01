//! The input history across sessions (D-047): one entry per line in `<home>/history`,
//! as Claude Code keeps earlier prompts for `↑`.

use std::io::Write as _;
use std::path::Path;

use crate::input::HISTORY;

/// The file's entries, oldest first, at most [`HISTORY`]; none when it does not exist.
///
/// # Errors
///
/// When the file exists but cannot be read.
pub fn load(path: &Path) -> Result<Vec<String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("history {}: {e}", path.display())),
    };
    let entries: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let over = entries.len().saturating_sub(HISTORY);
    let kept = entries[over..].to_vec();
    if over > HISTORY {
        // Rewritten now and then so the file stays small.
        std::fs::write(path, kept.join("\n") + "\n")
            .map_err(|e| format!("history {}: {e}", path.display()))?;
    }
    Ok(kept)
}

/// Appends one entry (line breaks become spaces).
///
/// # Errors
///
/// When the file cannot be opened or written.
pub fn append(path: &Path, entry: &str) -> Result<(), String> {
    let line = entry.replace(['\n', '\r'], " ");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("history {}: {e}", path.display()))?;
    writeln!(f, "{line}").map_err(|e| format!("history {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::{append, load};
    use crate::input::HISTORY;

    #[test]
    fn appends_loads_and_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        assert!(load(&path).unwrap().is_empty(), "no file yet");
        append(&path, "first").unwrap();
        append(&path, "two\nlines").unwrap();
        assert_eq!(load(&path).unwrap(), ["first", "two lines"]);
        for i in 0..HISTORY * 2 + 5 {
            append(&path, &format!("e{i}")).unwrap();
        }
        let kept = load(&path).unwrap();
        assert_eq!(kept.len(), HISTORY);
        assert_eq!(kept.last().map(String::as_str), Some("e404"));
        let lines = std::fs::read_to_string(&path).unwrap().lines().count();
        assert_eq!(lines, HISTORY, "the long file was trimmed");
    }
}
