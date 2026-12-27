//! The pure part of Chef's memory (#334): what a note may hold, how notes go into a
//! prompt, and what kind of work a step is. The store applies [`scrub_secrets`] and
//! [`clip_note`] to every note. Nothing here does I/O.

use std::collections::BTreeMap;

use crate::text::sanitize_multiline;

/// The longest note kept, in characters (not bytes). Longer text is cut by
/// [`clip_note`], so one note can never crowd the others out of a prompt.
pub const NOTE_MAX_CHARS: usize = 600;

/// The most notes [`render_notes`] puts into one prompt, however much budget is left.
pub const PROMPT_NOTES_MAX: usize = 5;

/// The default byte budget for the notes section of a prompt, passed to
/// [`render_notes`]. Small on purpose: notes are hints, not context.
pub const PROMPT_BUDGET_BYTES: usize = 1500;

/// What [`scrub_secrets`] puts in place of each secret it removes.
pub const REDACTED: &str = "[redacted]";

/// Key fragments that mark a `key=value` / `key: value` pair as secret. Matched
/// case-insensitively anywhere in the key, so `DB_PASSWORD`, `x-api-key`, and Turkish
/// `parola`, `sifre`, and `şifre` count.
const SECRET_KEYS: [&str; 14] = [
    "password",
    "passwd",
    "pwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "auth",
    "credential",
    "private_key",
    "parola",
    "sifre",
    "şifre",
];

/// Words after which an unquoted value continues with one more token, as in
/// `Authorization: Bearer abc`.
const AUTH_SCHEMES: [&str; 4] = ["bearer", "basic", "digest", "token"];

/// The shortest run [`scrub_secrets`] tests for entropy.
const ENTROPY_MIN_LEN: usize = 32;

/// Shannon entropy, in bits per character, at or above which a long mixed run counts
/// as random. English words and identifiers stay well below it; base64 and hex keys of
/// 32 characters or more land above it.
const ENTROPY_MIN_BITS: f64 = 3.5;

/// Lower-case hex runs this long are commit hashes and are kept.
const COMMIT_HASH_LEN: std::ops::RangeInclusive<usize> = 7..=40;

/// The least room, in bytes, [`render_notes`] needs to put a cut note into a prompt;
/// with less room a shortened note says too little to be worth its bytes.
const MIN_CUT_BYTES: usize = 24;

crate::string_enum! {
    /// The kind of work a step is, so an agent's track record tells them apart.
    pub enum WorkKind: "work kind" {
        /// Mending what is broken.
        Bugfix => "bugfix",
        /// Something new.
        Feature => "feature",
        /// The same behaviour, better arranged.
        Refactor => "refactor",
        /// Tests.
        Test => "test",
        /// Documentation.
        Docs => "docs",
        /// Nothing in the step says.
        General => "general",
    }
}

/// The kind of work a step is, guessed from its files when they are all documents or all
/// tests, else from the first word of its title (English or Turkish) that says so.
#[must_use]
pub fn classify_work(title: &str, files: &[String]) -> WorkKind {
    if !files.is_empty() && files.iter().all(|f| is_document(f)) {
        return WorkKind::Docs;
    }
    if !files.is_empty() && files.iter().all(|f| is_test(f)) {
        return WorkKind::Test;
    }
    let lower = title.replace(['I', 'İ'], "i").to_lowercase();
    let mut kinds = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(word_kind);
    while let Some(kind) = kinds.next() {
        match kind {
            // "Add tests", "implement the fix": what is added says more.
            Some(WorkKind::Feature) => {
                return kinds.next().flatten().unwrap_or(WorkKind::Feature);
            }
            Some(kind) => return kind,
            None => {}
        }
    }
    WorkKind::General
}

/// The kind of work a word of a title speaks of. Turkish words match by their beginning:
/// the endings vary.
fn word_kind(word: &str) -> Option<WorkKind> {
    let is = |words: &[&str]| words.contains(&word);
    let starts = |stems: &[&str]| stems.iter().any(|s| word.starts_with(s));
    if is(&["bug", "bugs", "bugfix", "fix", "fixes", "fixed", "fixing"])
        || starts(&["hata", "düzelt", "duzelt"])
    {
        Some(WorkKind::Bugfix)
    } else if starts(&["refactor", "cleanup", "simplif", "düzenle", "duzenle"]) {
        Some(WorkKind::Refactor)
    } else if is(&["spec", "specs"]) || starts(&["test"]) {
        Some(WorkKind::Test)
    } else if is(&["doc", "docs"]) || starts(&["document", "readme", "belge", "kılavuz", "kilavuz"])
    {
        Some(WorkKind::Docs)
    } else if is(&["add", "adds", "added", "adding"])
        || starts(&["implement", "feature"])
        || (word.starts_with("ekle") && !word.starts_with("eklent"))
    {
        Some(WorkKind::Feature)
    } else {
        None
    }
}

fn is_document(file: &str) -> bool {
    let file = file.to_lowercase().replace('\\', "/");
    file.starts_with("docs/")
        || file.contains("/docs/")
        || std::path::Path::new(&file)
            .extension()
            .is_some_and(|e| e == "md" || e == "mdx")
}

fn is_test(file: &str) -> bool {
    let file = file.to_lowercase().replace('\\', "/");
    let name = file.rsplit('/').next().unwrap_or(&file);
    let stem = name.split('.').next().unwrap_or(name);
    file.split('/')
        .any(|part| part == "tests" || part == "test")
        || stem.starts_with("test_")
        || stem.ends_with("_test")
        || name.contains(".test.")
        || name.contains(".spec.")
}

/// Removes secrets from `text`, putting [`REDACTED`] in place of each one, so a note
/// can be stored and later shown to agents. It removes:
///
/// - **API-key shapes:** `sk-…` (with `sk-ant-`, `sk-proj-`), GitHub `ghp_`, `gho_`,
///   `ghu_`, `ghs_`, `ghr_` and `github_pat_` tokens, Slack `xoxa-`/`xoxb-`/`xoxp-`/
///   `xoxr-`/`xoxs-` tokens, AWS `AKIA`/`ASIA` key ids, `Bearer <token>` (any case;
///   the word `Bearer` stays and whatever word follows it goes, so prose such as
///   "the bearer of bad news" loses one word, the safe mistake) and JWT-shaped tokens
///   (three base64url segments joined by dots, the first starting with `eyJ`).
/// - **URL credentials:** passwords in userinfo immediately after `scheme://`, such as
///   `https://user:password@host`, are replaced while the rest of the URL stays intact.
/// - **Secret settings:** `key=value`, `key: value` and `"key": "value"` where the key
///   contains `password`, `passwd`, `pwd`, `secret`, `token`, `api_key`, `apikey`,
///   `api-key`, `auth`, `credential`, `private_key`, `parola`, `sifre` or `şifre` in any
///   case. The key and any
///   quotes stay; only the value goes. `Authorization: Bearer abc` loses both words of
///   its value. A separator must follow the key, so prose like `token count is 3` is
///   kept; prose like `auth: we retried` loses one word, which errs on the safe side.
/// - **PEM blocks:** from `-----BEGIN …-----` through the next `-----END …-----`, or to
///   the end of the text when the block is not closed.
/// - **Long random strings:** a run of at least 32 token characters (ASCII letters,
///   digits and `+/=_-`) that holds both letters and digits and has a Shannon entropy of
///   at least 3.5 bits per character. A run with `/` but no upper-case letter is taken
///   for a path or URL and kept.
///
/// A run of 7 to 40 lower-case hex digits is a commit hash and is always kept: it is
/// useful in a lesson ("reverted in 70415b7") and is not a secret. Longer hex runs are
/// treated like any other random string.
///
/// The function never panics and only cuts the text between characters, so the result
/// is valid UTF-8 with every non-secret character as it was.
///
/// ```
/// use openchef_core::memory::scrub_secrets;
///
/// assert_eq!(
///     scrub_secrets("set DB_PASSWORD=hunter2 then run"),
///     "set DB_PASSWORD=[redacted] then run"
/// );
/// assert_eq!(scrub_secrets("reverted in 70415b7"), "reverted in 70415b7");
/// ```
#[must_use]
pub fn scrub_secrets(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let chars = scrub_pem(&chars);
    let chars = scrub_url_passwords(&chars);
    let chars = scrub_key_values(&chars);
    let chars = scrub_token_shapes(&chars);
    scrub_high_entropy(&chars).into_iter().collect()
}

/// Makes `text` fit to be a note: control characters go (newlines stay, tabs become
/// spaces), the ends are trimmed and the text is cut to [`NOTE_MAX_CHARS`] characters,
/// the last of them `…` when it was cut. It does not scrub secrets; the store runs
/// [`scrub_secrets`] first.
#[must_use]
pub fn clip_note(text: &str) -> String {
    let clean = sanitize_multiline(text).replace('\t', " ");
    let trimmed = clean.trim();
    if trimmed.chars().count() <= NOTE_MAX_CHARS {
        return trimmed.to_owned();
    }
    let cut: String = trimmed.chars().take(NOTE_MAX_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Renders notes for a prompt as `- note` lines, each ending in a newline, using at
/// most `budget_bytes` bytes and at most [`PROMPT_NOTES_MAX`] notes.
///
/// `notes` must already be ordered, most relevant or newest first; the order is kept.
/// A note over several lines is flattened to one, with runs of whitespace (and control
/// characters) folded into single spaces; a note left empty is skipped.
///
/// When the next note does not fit whole, it is cut on a character boundary and ends in
/// `…` if at least 24 bytes of budget remain; otherwise it is left out. Either way no
/// note follows it, so a cut note is always the last line. Empty `notes` or a budget of
/// 0 gives an empty string.
#[must_use]
pub fn render_notes(notes: &[&str], budget_bytes: usize) -> String {
    let mut out = String::new();
    let flat = notes
        .iter()
        .map(|note| flatten(note))
        .filter(|note| !note.is_empty());
    for note in flat.take(PROMPT_NOTES_MAX) {
        let room = budget_bytes.saturating_sub(out.len());
        let line = format!("- {note}\n");
        if line.len() <= room {
            out.push_str(&line);
            continue;
        }
        if room >= MIN_CUT_BYTES {
            let text_room = room - "- ".len() - "…\n".len();
            let cut = prefix_within(&note, text_room).trim_end();
            out.push_str("- ");
            out.push_str(cut);
            out.push_str("…\n");
        }
        break;
    }
    out
}

/// One line of note text: controls dropped, whitespace folded.
fn flatten(note: &str) -> String {
    sanitize_multiline(note)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The longest prefix of `s` of at most `max` bytes that ends on a character boundary.
fn prefix_within(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.get(..end).unwrap_or("")
}

fn scrub_pem(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if at(chars, i, "-----BEGIN ") {
            out.extend(REDACTED.chars());
            i = pem_end(chars, i);
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// Where the PEM block starting at `start` ends: after its `-----END …-----` line, or
/// at the end of the text.
fn pem_end(chars: &[char], start: usize) -> usize {
    let header_end = find(chars, start + "-----BEGIN ".len(), "-----")
        .map_or(chars.len(), |p| p + "-----".len());
    let Some(end) = find(chars, header_end, "-----END ") else {
        return chars.len();
    };
    find(chars, end + "-----END ".len(), "-----").map_or(chars.len(), |p| p + "-----".len())
}

fn is_key_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

fn scrub_key_values(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if !is_key_char(c) {
            out.push(c);
            i += 1;
            continue;
        }
        // The scan always stops on a non-key character, so `i` starts a whole key.
        let key_end = i + run_len(chars, i, is_key_char);
        let key = slice(chars, i, key_end);
        out.extend_from_slice(key);
        i = key_end;
        if !is_secret_key(key) {
            continue;
        }
        if let Some((start, end)) = secret_value(chars, key_end) {
            out.extend_from_slice(slice(chars, key_end, start));
            out.extend(REDACTED.chars());
            i = end;
        }
    }
    out
}

fn is_secret_key(key: &[char]) -> bool {
    let lower: String = key.iter().flat_map(|c| c.to_lowercase()).collect();
    // Unicode lowercasing expands Turkish dotted capital İ to `i` plus a combining
    // dot, so compare against both its normalized spelling and a dotless-free form.
    let folded: String = lower.chars().filter(|&c| c != '\u{0307}').collect();
    SECRET_KEYS
        .iter()
        .any(|k| lower.contains(k) || folded.contains(k))
}

/// Replaces passwords in URL userinfo, which is bounded by the URL authority prefix.
fn scrub_url_passwords(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let Some(scheme_end) = url_scheme_end(chars, i) else {
            out.push(chars[i]);
            i += 1;
            continue;
        };
        out.extend_from_slice(slice(chars, i, scheme_end));
        let authority_end = scheme_end
            + run_len(chars, scheme_end, |c| {
                !c.is_whitespace() && !matches!(c, '/' | '?' | '#')
            });
        let authority = slice(chars, scheme_end, authority_end);
        if let Some(at_pos) = authority.iter().rposition(|&c| c == '@') {
            let userinfo = slice(authority, 0, at_pos);
            if let Some(colon) = userinfo.iter().position(|&c| c == ':') {
                out.extend_from_slice(slice(userinfo, 0, colon + 1));
                out.extend(REDACTED.chars());
                out.push('@');
                out.extend_from_slice(slice(authority, at_pos + 1, authority.len()));
            } else {
                out.extend_from_slice(authority);
            }
        } else {
            out.extend_from_slice(authority);
        }
        i = authority_end;
    }
    out
}

/// Returns the end of a `scheme://` prefix starting at `i`.
fn url_scheme_end(chars: &[char], i: usize) -> Option<usize> {
    let first = *chars.get(i)?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut j = i + 1;
    while chars
        .get(j)
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        j += 1;
    }
    (at(chars, j, "://")).then_some(j + 3)
}

/// The span of the value after the key ending at `key_end`, if a separator and a
/// non-empty value follow it. For a quoted value the span is inside the quotes.
fn secret_value(chars: &[char], key_end: usize) -> Option<(usize, usize)> {
    let mut j = key_end;
    if matches!(chars.get(j), Some('"' | '\'')) {
        j += 1;
    }
    j += run_len(chars, j, is_blank);
    let sep = *chars.get(j)?;
    // `==` is a comparison and `::` a path, not settings.
    if !matches!(sep, '=' | ':')
        || chars.get(j + 1) == Some(&sep)
        || (sep == ':' && chars.get(j + 1) == Some(&'/'))
    {
        return None;
    }
    j += 1;
    j += run_len(chars, j, is_blank);
    if let q @ ('"' | '\'') = *chars.get(j)? {
        let start = j + 1;
        let len = run_len(chars, start, |c| c != q && c != '\n');
        return (len > 0).then_some((start, start + len));
    }
    let mut end = j + run_len(chars, j, is_value_char);
    if end == j {
        return None;
    }
    if is_auth_scheme(slice(chars, j, end)) {
        let gap = run_len(chars, end, is_blank);
        let next = run_len(chars, end + gap, is_value_char);
        if gap > 0 && next > 0 {
            end += gap + next;
        }
    }
    Some((j, end))
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn is_value_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, ',' | ';' | '"' | '\'' | '&' | ')' | ']' | '}')
}

fn is_auth_scheme(word: &[char]) -> bool {
    let lower: String = word.iter().map(char::to_ascii_lowercase).collect();
    AUTH_SCHEMES.contains(&lower.as_str())
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn scrub_token_shapes(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        let boundary = i
            .checked_sub(1)
            .and_then(|p| chars.get(p))
            .is_none_or(|&p| !is_word_char(p));
        if boundary && let Some((keep, len)) = token_at(chars, i) {
            out.extend_from_slice(slice(chars, i, i + keep));
            out.extend(REDACTED.chars());
            i += len;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

/// A token starting at `i`: how many of its characters to keep (the `Bearer ` word) and
/// how long it is in all.
fn token_at(chars: &[char], i: usize) -> Option<(usize, usize)> {
    let github = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_"];
    let whole = prefixed(chars, i, "sk-", 20, is_word_char)
        .or_else(|| {
            github
                .iter()
                .find_map(|p| prefixed(chars, i, p, 20, |c| c.is_ascii_alphanumeric()))
        })
        .or_else(|| prefixed(chars, i, "github_pat_", 20, is_b64url))
        .or_else(|| slack_token(chars, i))
        .or_else(|| aws_key_id(chars, i))
        .or_else(|| jwt(chars, i));
    whole.map(|len| (0, len)).or_else(|| bearer(chars, i))
}

/// The length of `prefix` plus at least `min_body` body characters at `i`.
fn prefixed(
    chars: &[char],
    i: usize,
    prefix: &str,
    min_body: usize,
    body: fn(char) -> bool,
) -> Option<usize> {
    if !at(chars, i, prefix) {
        return None;
    }
    let p = prefix.chars().count();
    let n = run_len(chars, i + p, body);
    (n >= min_body).then_some(p + n)
}

fn slack_token(chars: &[char], i: usize) -> Option<usize> {
    let kind_ok = matches!(chars.get(i + 3), Some('a' | 'b' | 'p' | 'r' | 's'));
    if !at(chars, i, "xox") || !kind_ok || chars.get(i + 4) != Some(&'-') {
        return None;
    }
    let n = run_len(chars, i + 5, |c| c.is_ascii_alphanumeric() || c == '-');
    (n >= 10).then_some(5 + n)
}

fn aws_key_id(chars: &[char], i: usize) -> Option<usize> {
    if !at(chars, i, "AKIA") && !at(chars, i, "ASIA") {
        return None;
    }
    let n = run_len(chars, i + 4, |c| {
        c.is_ascii_uppercase() || c.is_ascii_digit()
    });
    let end = i + 4 + n;
    let ends_cleanly = chars.get(end).is_none_or(|&c| !is_word_char(c));
    (n == 16 && ends_cleanly).then_some(4 + n)
}

fn is_b64url(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

fn jwt(chars: &[char], i: usize) -> Option<usize> {
    if !at(chars, i, "eyJ") {
        return None;
    }
    let mut end = i;
    for segment in 0..3 {
        if segment > 0 {
            if chars.get(end) != Some(&'.') {
                return None;
            }
            end += 1;
        }
        let n = run_len(chars, end, is_b64url);
        if n == 0 {
            return None;
        }
        end += n;
    }
    Some(end - i)
}

fn bearer(chars: &[char], i: usize) -> Option<(usize, usize)> {
    let word = "bearer".len();
    let is_word = slice(chars, i, i + word)
        .iter()
        .collect::<String>()
        .eq_ignore_ascii_case("bearer");
    if !is_word {
        return None;
    }
    let gap = run_len(chars, i + word, is_blank);
    let keep = word + gap;
    let n = run_len(chars, i + keep, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '+' | '/' | '=' | '-')
    });
    // Every value after the scheme goes, whatever its length or spelling: telling a
    // token from prose ("bearer of bad news") would let short tokens through, and
    // losing one prose word is the safe mistake.
    (gap > 0 && n > 0).then_some((keep, keep + n))
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-')
}

fn scrub_high_entropy(chars: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if !is_token_char(c) {
            out.push(c);
            i += 1;
            continue;
        }
        let end = i + run_len(chars, i, is_token_char);
        let run = slice(chars, i, end);
        if looks_random(run) {
            out.extend(REDACTED.chars());
        } else {
            out.extend_from_slice(run);
        }
        i = end;
    }
    out
}

fn looks_random(run: &[char]) -> bool {
    if run.len() < ENTROPY_MIN_LEN || is_commit_hash(run) {
        return false;
    }
    let mixed = run.iter().any(char::is_ascii_digit) && run.iter().any(char::is_ascii_alphabetic);
    let path_like = run.contains(&'/') && !run.iter().any(char::is_ascii_uppercase);
    mixed && !path_like && entropy_bits(run) >= ENTROPY_MIN_BITS
}

fn is_commit_hash(run: &[char]) -> bool {
    COMMIT_HASH_LEN.contains(&run.len())
        && run
            .iter()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(c))
}

/// Shannon entropy of `run` in bits per character.
fn entropy_bits(run: &[char]) -> f64 {
    let mut counts: BTreeMap<char, u32> = BTreeMap::new();
    for &c in run {
        *counts.entry(c).or_insert(0) += 1;
    }
    let total = f64::from(u32::try_from(run.len()).unwrap_or(u32::MAX));
    counts
        .values()
        .map(|&n| {
            let p = f64::from(n) / total;
            -p * p.log2()
        })
        .sum()
}

/// `chars[from..to]`, clamped to the slice instead of panicking.
fn slice(chars: &[char], from: usize, to: usize) -> &[char] {
    let to = to.min(chars.len());
    chars.get(from.min(to)..to).unwrap_or_default()
}

/// How many characters from `from` on satisfy `pred`.
fn run_len(chars: &[char], from: usize, pred: impl Fn(char) -> bool) -> usize {
    chars
        .get(from..)
        .map_or(0, |rest| rest.iter().take_while(|&&c| pred(c)).count())
}

/// Whether `pat` occurs in `chars` at `i`.
fn at(chars: &[char], i: usize, pat: &str) -> bool {
    (i..)
        .zip(pat.chars())
        .all(|(k, p)| chars.get(k) == Some(&p))
}

/// The first position at or after `from` where `pat` occurs.
fn find(chars: &[char], from: usize, pat: &str) -> Option<usize> {
    (from..chars.len()).find(|&i| at(chars, i, pat))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn scrub_removes_api_key_shapes() {
        let cases = [
            // API-key shapes.
            (
                "use sk-ant-api03-AbCdEf0123456789_xyzXYZ-abc now",
                "use [redacted] now",
            ),
            (
                "key sk-proj-abcdefghijklmnop1234567890 set",
                "key [redacted] set",
            ),
            ("plain sk-abcdefghijklmnopqrstuvwx1234", "plain [redacted]"),
            (
                "token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 here",
                "token [redacted] here",
            ),
            ("got gho_abcdefghij0123456789ABCD.", "got [redacted]."),
            ("got ghu_abcdefghij0123456789ABCD!", "got [redacted]!"),
            ("got ghs_abcdefghij0123456789ABCD", "got [redacted]"),
            ("got ghr_abcdefghij0123456789ABCD", "got [redacted]"),
            (
                "pat github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz ok",
                "pat [redacted] ok",
            ),
            (
                "slack xoxb-1234567890-abcdefghij end",
                "slack [redacted] end",
            ),
            ("slack xoxa-1234567890-abc end", "slack [redacted] end"),
            ("slack xoxp-1234567890-abc end", "slack [redacted] end"),
            ("slack xoxr-1234567890-abc end", "slack [redacted] end"),
            ("slack xoxs-1234567890-abc end", "slack [redacted] end"),
            ("key AKIAIOSFODNN7EXAMPLE used", "key [redacted] used"),
            ("key ASIAABCDEFGHIJKLMNOP used", "key [redacted] used"),
            (
                "curl -H Bearer abcDEF123456789xyz works",
                "curl -H Bearer [redacted] works",
            ),
            ("send bearer abc.DEF-123_xyz", "send bearer [redacted]"),
            ("send BEARER abc123def456", "send BEARER [redacted]"),
            ("send Bearer abcdefghijklmnop", "send Bearer [redacted]"),
            ("send bearer ABCdefGH now", "send bearer [redacted] now"),
            ("send Bearer Xyz now", "send Bearer [redacted] now"),
            ("send Bearer abc", "send Bearer [redacted]"),
            ("the bearer of bad news", "the bearer [redacted] bad news"),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk back",
                "jwt [redacted] back",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(scrub_secrets(input), want, "input: {input:?}");
        }
    }

    #[test]
    fn scrub_removes_settings_pem_blocks_and_random_strings() {
        let cases = [
            // Secret settings: the key stays, the value goes.
            (
                "set DB_PASSWORD=hunter2 and more",
                "set DB_PASSWORD=[redacted] and more",
            ),
            ("x-api-key: abc123 sent", "x-api-key: [redacted] sent"),
            (
                r#"{"api_key": "s3cr3t value", "n": 1}"#,
                r#"{"api_key": "[redacted]", "n": 1}"#,
            ),
            ("passwd=foo bar", "passwd=[redacted] bar"),
            ("pwd: baz qux", "pwd: [redacted] qux"),
            (
                "client_secret = xyz done",
                "client_secret = [redacted] done",
            ),
            ("GITHUB_TOKEN=abc def", "GITHUB_TOKEN=[redacted] def"),
            ("apikey=1 and", "apikey=[redacted] and"),
            ("Api-Key: v1 and", "Api-Key: [redacted] and"),
            ("auth: x y", "auth: [redacted] y"),
            ("credentials=x y", "credentials=[redacted] y"),
            ("private_key = 'abc def' z", "private_key = '[redacted]' z"),
            ("url ?token=abc&page=2", "url ?token=[redacted]&page=2"),
            (
                "Authorization: Bearer abc123def456ghi789 sent",
                "Authorization: [redacted] sent",
            ),
            (
                "Authorization: Basic dXNlcjpwYXNz sent",
                "Authorization: [redacted] sent",
            ),
            // PEM blocks.
            (
                "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\nabc\n-----END RSA PRIVATE KEY-----\nafter",
                "before\n[redacted]\nafter",
            ),
            (
                "x -----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEA\nnever closed",
                "x [redacted]",
            ),
            // Long random strings.
            (
                "blob Zx8aQ2mN7pL4vR9tK1wY6cB3hJ5gF0dS end",
                "blob [redacted] end",
            ),
            (
                "b64 aGVsbG8gd29ybGQgdGhpcyBpcyBhIHRlc3Qgc3RyaW5n+/== end",
                "b64 [redacted] end",
            ),
            (
                "sha256 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08 end",
                "sha256 [redacted] end",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(scrub_secrets(input), want, "input: {input:?}");
        }
    }

    #[test]
    fn scrub_removes_url_userinfo_passwords_only() {
        let cases = [
            (
                "postgres://kullanici:parola@sunucu",
                "postgres://kullanici:[redacted]@sunucu",
            ),
            ("postgres://:parola@sunucu", "postgres://:[redacted]@sunucu"),
            (
                "postgresql://u:p@h:5432/db",
                "postgresql://u:[redacted]@h:5432/db",
            ),
            (
                "https://user:pass@example.com/path",
                "https://user:[redacted]@example.com/path",
            ),
            (
                "redis://:secret@localhost:6379",
                "redis://:[redacted]@localhost:6379",
            ),
            (
                "https://example.com:8080/path",
                "https://example.com:8080/path",
            ),
            ("https://example.com/a@b", "https://example.com/a@b"),
            (
                "https://github.com/ugurboz/openchef/issues/334",
                "https://github.com/ugurboz/openchef/issues/334",
            ),
            (
                "ssh://git@github.com/org/repo",
                "ssh://git@github.com/org/repo",
            ),
            ("https://user:pass/path@host", "https://user:pass/path@host"),
            (
                "https://user:pass?query@host",
                "https://user:pass?query@host",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(scrub_secrets(input), want, "input: {input:?}");
        }
    }

    #[test]
    fn scrub_matches_turkish_secret_keys_case_insensitively() {
        let cases = [
            ("parola=gizli", "parola=[redacted]"),
            ("parola: gizli", "parola: [redacted]"),
            ("DB_PAROLA=123", "DB_PAROLA=[redacted]"),
            ("sifre=gizli", "sifre=[redacted]"),
            ("şifre=gizli", "şifre=[redacted]"),
            ("ŞİFRE=gizli", "ŞİFRE=[redacted]"),
            (
                "şifre için GITHUB_TOKEN=ğüş123 kullanıldı",
                "şifre için GITHUB_TOKEN=[redacted] kullanıldı",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(scrub_secrets(input), want, "input: {input:?}");
        }
    }

    #[test]
    fn scrub_keeps_ordinary_text() {
        let cases = [
            "The tests pass after we moved the fixture into a temp dir.",
            "cargo nextest run --workspace",
            "crates/openchef-store/src/memory.rs",
            "token count is 3",
            "fixed in commit 70415b7 last week",
            "reverted 0123456789abcdef0123456789abcdef01234567 by hand",
            "merged c2c78da2f80bd1fe13030d8ccf59f0a1b2c3d4e5",
            "Türkçe: değişiklik için ğüşıöç harfleri ve İĞÜŞÖÇ çalışıyor",
            "see https://github.com/ugurboz/openchef/issues/334 for details",
            "docs at https://example.com/a/very/long/path/with/segments/2026/12/27/page",
            "sk-learn is a library, the task-sk-1 too",
            "bearers carry it",
            "CamelCaseIdentifierWithoutAnyDigitsHereAtAll",
            "if a == b && token::parse(x) { }",
            "run_tests_for_the_workspace_and_check_formatting_too",
            "",
        ];
        for input in cases {
            assert_eq!(scrub_secrets(input), input, "input: {input:?}");
        }
    }

    #[test]
    fn scrub_keeps_multibyte_text_around_a_secret() {
        assert_eq!(
            scrub_secrets("şifre için GITHUB_TOKEN=ğüş123 kullanıldı"),
            "şifre için GITHUB_TOKEN=[redacted] kullanıldı"
        );
    }

    #[test]
    fn clip_note_at_and_over_the_limit() {
        let exact = "a".repeat(NOTE_MAX_CHARS);
        assert_eq!(clip_note(&exact), exact);

        let over = "a".repeat(NOTE_MAX_CHARS + 1);
        let clipped = clip_note(&over);
        assert_eq!(clipped.chars().count(), NOTE_MAX_CHARS);
        assert!(clipped.ends_with('…'));

        let wide = "ğü".repeat(NOTE_MAX_CHARS);
        let clipped = clip_note(&wide);
        assert_eq!(clipped.chars().count(), NOTE_MAX_CHARS);
        assert!(clipped.ends_with('…'));
        assert!(clipped.starts_with("ğüğü"));

        let wide_exact = "ç".repeat(NOTE_MAX_CHARS);
        assert_eq!(clip_note(&wide_exact), wide_exact);
    }

    #[test]
    fn clip_note_cleans_and_trims() {
        assert_eq!(clip_note("  a\x1b[1mb\r\nc\td \n"), "a[1mb\nc d");
        assert_eq!(clip_note(" \n\t "), "");
    }

    #[test]
    fn render_notes_keeps_order_and_flattens() {
        let notes = ["newest: run nextest", "older\nnote  over\tlines", "oldest"];
        assert_eq!(
            render_notes(&notes, PROMPT_BUDGET_BYTES),
            "- newest: run nextest\n- older note over lines\n- oldest\n"
        );
    }

    #[test]
    fn render_notes_caps_the_note_count() {
        let notes = ["1", "2", "3", "4", "5", "6", "7"];
        let out = render_notes(&notes, PROMPT_BUDGET_BYTES);
        assert_eq!(out, "- 1\n- 2\n- 3\n- 4\n- 5\n");
        assert_eq!(out.lines().count(), PROMPT_NOTES_MAX);
    }

    #[test]
    fn render_notes_skips_empty_notes() {
        assert_eq!(render_notes(&["", " \n ", "x"], 100), "- x\n");
    }

    #[test]
    fn render_notes_empty_input_or_budget() {
        assert_eq!(render_notes(&[], PROMPT_BUDGET_BYTES), "");
        assert_eq!(render_notes(&["note"], 0), "");
    }

    #[test]
    fn render_notes_respects_every_budget() {
        let long = "ğüşıöç ".repeat(40);
        let notes = ["kısa not", long.as_str(), "üçüncü not ğ", "dört"];
        let full = render_notes(&notes, usize::MAX);
        for budget in 0..=full.len() + 10 {
            let out = render_notes(&notes, budget);
            assert!(out.len() <= budget, "budget {budget}: {} bytes", out.len());
            assert!(full.starts_with(out.trim_end_matches(['…', '\n'])));
            for line in out.lines() {
                assert!(line.starts_with("- "), "budget {budget}: {line:?}");
            }
        }
    }

    #[test]
    fn render_notes_cuts_the_last_note_or_stops() {
        let notes = ["first", "second note that is rather long for the room"];
        // "- first\n" is 8 bytes; 30 more leaves room for a cut note.
        let out = render_notes(&notes, 38);
        assert!(out.starts_with("- first\n- second"));
        assert!(out.ends_with("…\n"));
        assert!(out.len() <= 38);
        // Too little room left: the second note is left out.
        assert_eq!(render_notes(&notes, 8 + MIN_CUT_BYTES - 1), "- first\n");
    }

    proptest! {
        #[test]
        fn scrub_and_render_never_panic(text in "\\PC{0,200}", budget in 0usize..400) {
            let scrubbed = scrub_secrets(&text);
            let clipped = clip_note(&scrubbed);
            prop_assert!(clipped.chars().count() <= NOTE_MAX_CHARS);
            let out = render_notes(&[&clipped, &text], budget);
            prop_assert!(out.len() <= budget);
        }
    }

    #[test]
    fn a_title_says_what_kind_of_work_a_step_is() {
        for (title, kind) in [
            ("Fix the integration audit's findings", WorkKind::Bugfix),
            (
                "Implement fix 1 (#334): work-kind detection",
                WorkKind::Bugfix,
            ),
            ("Düzeltmesi gereken hata", WorkKind::Bugfix),
            ("Add Chef's remember tool", WorkKind::Feature),
            ("Add the export with tests", WorkKind::Feature),
            (
                "Alışkanlık kaydını motora ekle ve test et",
                WorkKind::Feature,
            ),
            ("Yeni davranış eklendi", WorkKind::Feature),
            ("Add tests for the parser", WorkKind::Test),
            ("Testleri güncelle", WorkKind::Test),
            ("TEST scorecard routing", WorkKind::Test),
            ("Refactor module boundaries", WorkKind::Refactor),
            ("Modülleri yeniden düzenle", WorkKind::Refactor),
            ("Write docs for memory behavior", WorkKind::Docs),
            ("KILAVUZ güncellensin", WorkKind::Docs),
            // Only the beginning of a word counts, and not every word that begins so.
            ("Fixture example", WorkKind::General),
            ("Address parsing", WorkKind::General),
            ("Docker image", WorkKind::General),
            ("Specific behavior", WorkKind::General),
            ("Bugün listesi", WorkKind::General),
            ("Eklenti listesi", WorkKind::General),
        ] {
            assert_eq!(classify_work(title, &[]), kind, "{title}");
        }
    }

    #[test]
    fn files_of_one_kind_decide_before_the_title() {
        let of = |title: &str, files: &[&str]| {
            let files: Vec<String> = files.iter().map(|f| (*f).to_owned()).collect();
            classify_work(title, &files)
        };
        assert_eq!(of("Add the page", &["site/usage.mdx"]), WorkKind::Docs);
        assert_eq!(of("", &["docs/a.svg", "README.md"]), WorkKind::Docs);
        assert_eq!(of("Add cases", &["tests/test_a.py"]), WorkKind::Test);
        assert_eq!(of("Add cases", &["src/a.test.ts"]), WorkKind::Test);
        assert_eq!(
            of("Add cases", &["src/a.rs", "tests/a.rs"]),
            WorkKind::Feature
        );
    }
}
