//! Setting one key of `config.toml` in place (#148, R7.O6): `/settings` changes a value
//! and leaves every other line, comment and the order as the user wrote them, the way
//! [`crate::with_models`] rewrites only the `[models]` tables.

use toml::Value;

use crate::{Config, Error};

/// `text` (a whole `config.toml`) with `key = value` in `[table]` (a dotted name such as
/// `pools.claude`); every other line is kept byte for byte. An existing key keeps its
/// spacing and trailing comment; a missing key goes after the table's last key; a
/// missing table is added at the end.
///
/// shortcut: line-based, so a key written as a dotted key outside its table or as a
/// multi-line value is not found; the check below refuses the result instead of writing
/// it. Upgrade to `toml_edit` if `/settings` ever needs such files.
///
/// # Errors
///
/// When the result is not a valid configuration ([`Config::parse`]): a value the rules
/// refuse, or a file this cannot edit safely.
pub fn with_value(text: &str, table: &str, key: &str, value: &Value) -> Result<String, Error> {
    with_values(text, &[(table, key, value.clone())])
}

/// [`with_value`] for several `(table, key, value)` at once, checked only after the
/// last: one change may be valid only with another (`chef.reserve` must stay at or
/// below `chef.spare_below`).
///
/// # Errors
///
/// As [`with_value`].
pub fn with_values(text: &str, values: &[(&str, &str, Value)]) -> Result<String, Error> {
    let edited = values
        .iter()
        .fold(text.to_owned(), |t, (table, key, value)| {
            set(&t, table, key, value)
        });
    // Checked before anyone writes it: a broken config would stop the next start.
    Config::parse(&edited)?;
    Ok(edited)
}

/// `text` with `key = value` in `[table]`, unchecked.
fn set(text: &str, table: &str, key: &str, value: &Value) -> String {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    if let Some((start, end)) = section(&lines, table) {
        let keys = start + 1..end;
        if let Some(i) = keys.clone().find(|i| key_of(&lines[*i]) == Some(key)) {
            lines[i] = replaced(&lines[i], value);
        } else {
            let after = keys.rev().find(|i| key_of(&lines[*i]).is_some());
            let at = after.unwrap_or(start) + 1;
            lines.insert(at, format!("{key} = {value}{newline}"));
        }
    } else {
        if lines.last().is_some_and(|l| !l.ends_with('\n')) {
            lines.push(newline.to_owned());
        }
        if !lines.is_empty() {
            lines.push(newline.to_owned());
        }
        lines.push(format!("[{table}]{newline}{key} = {value}{newline}"));
    }
    lines.concat()
}

/// The line indexes of `[table]`: its header and the first line after it (the next
/// header or the end).
fn section(lines: &[String], table: &str) -> Option<(usize, usize)> {
    let start = lines
        .iter()
        .position(|l| header(l).is_some_and(|h| h == table))?;
    let end = lines
        .iter()
        .skip(start + 1)
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |n| start + 1 + n);
    Some((start, end))
}

/// The table a `[header]` line opens, without spaces or quotes; `None` for any other
/// line, including `[[array]]` headers.
fn header(line: &str) -> Option<String> {
    let inner = line.trim().strip_prefix('[')?;
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.split(']').next()?;
    Some(
        name.chars()
            .filter(|c| !c.is_whitespace() && *c != '"')
            .collect(),
    )
}

/// The key a `key = value` line sets, without quotes.
fn key_of(line: &str) -> Option<&str> {
    let line = line.trim_start();
    if line.starts_with('#') {
        return None;
    }
    let (key, _) = line.split_once('=')?;
    Some(key.trim().trim_matches('"'))
}

/// `line` with its value replaced by `value`, keeping the spacing around it, the
/// trailing comment and the line ending.
fn replaced(line: &str, value: &Value) -> String {
    let Some((before, rest)) = line.split_once('=') else {
        return line.to_owned();
    };
    let body = rest.trim_end_matches(['\r', '\n']);
    let ending = &rest[body.len()..];
    let (old, comment) = body.split_at(comment_start(body));
    let lead = &old[..old.len() - old.trim_start().len()];
    let trail = &old[old.trim_end().len()..];
    format!("{before}={lead}{value}{trail}{comment}{ending}")
}

/// Where a trailing `# comment` starts in `value`, outside strings; its length if none.
fn comment_start(value: &str) -> usize {
    let mut quote = None;
    for (i, c) in value.char_indices() {
        match (quote, c) {
            (None, '#') => return i,
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            _ => {}
        }
    }
    value.len()
}
