//! Keys as the TUI wants them, whatever the terminal sends (R6.6, D-058): one key per
//! press, `AltGr` characters as typed, and a paste as one message that never submits.
//! Pure: the input thread runs it on what crossterm reads, the tests on recorded keys.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::app::Msg;

/// The keyboard rules that differ by operating system; passed in, so every CI system
/// runs the Windows rules too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Windows: `AltGr` arrives as `ctrl+alt`, and every key has a release.
    Windows,
    /// macOS, Linux and the other unixes.
    Unix,
}

impl Platform {
    /// The system this program runs on.
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Unix
        }
    }
}

/// The most characters remembered as held down; more means releases were lost.
const HELD_MAX: usize = 16;

/// Turns key events into the keys the TUI acts on: presses and repeats pass, releases
/// are dropped, except the release that is the only event of a character typed as an
/// Alt+numpad code; on Windows `AltGr` (`ctrl+alt` with a character) becomes the plain
/// character.
#[derive(Debug, Clone)]
pub struct Normaliser {
    platform: Platform,
    /// Characters pressed and not released yet.
    held: Vec<char>,
}

impl Normaliser {
    /// A normaliser with the rules of `platform`.
    #[must_use]
    pub const fn new(platform: Platform) -> Self {
        Self {
            platform,
            held: Vec::new(),
        }
    }

    /// The key `k` stands for, or `None` when it is only a release.
    pub fn key(&mut self, k: KeyEvent) -> Option<KeyEvent> {
        let k = self.altgr(k);
        match k.kind {
            KeyEventKind::Press | KeyEventKind::Repeat => {
                if let KeyCode::Char(c) = k.code {
                    self.hold(c);
                }
                Some(k)
            }
            KeyEventKind::Release => {
                let KeyCode::Char(c) = k.code else {
                    return None;
                };
                if self.held.is_empty() {
                    // The console kept the press of its own shortcut (`ctrl+v` pastes):
                    // its release is not a character. An Alt code types what the
                    // keyboard lacks, never a plain letter or digit.
                    if c.is_ascii_alphanumeric() {
                        return None;
                    }
                    // No key is down: a character typed as an Alt code (Windows sends
                    // it only as the release of Alt).
                    let mut typed =
                        KeyEvent::new_with_kind(k.code, k.modifiers, KeyEventKind::Press);
                    typed.modifiers.remove(KeyModifiers::ALT);
                    return Some(typed);
                }
                // The release may carry another character than its press (shift let go
                // first): any held key is the one released.
                let at = self
                    .held
                    .iter()
                    .position(|h| h.to_lowercase().eq(c.to_lowercase()))
                    .unwrap_or(0);
                self.held.remove(at);
                None
            }
        }
    }

    fn hold(&mut self, c: char) {
        if self.held.contains(&c) {
            return;
        }
        if self.held.len() >= HELD_MAX {
            self.held.remove(0);
        }
        self.held.push(c);
    }

    /// Windows reports `AltGr` as `ctrl+alt`; no binding uses `ctrl+alt`, so a character
    /// with both is a typed character. Letters too: a Turkish Q keyboard has `i` on
    /// `AltGr`, and conhost pastes every `i` as `ctrl+alt+i`.
    fn altgr(&self, mut k: KeyEvent) -> KeyEvent {
        let both = KeyModifiers::CONTROL | KeyModifiers::ALT;
        if self.platform == Platform::Windows
            && k.modifiers.contains(both)
            && matches!(k.code, KeyCode::Char(_))
        {
            k.modifiers.remove(both);
        }
        k
    }
}

/// Whether `k` is the paste shortcut a console passed on instead of pasting: conhost
/// in raw mode sends `ctrl+v` as a key. Windows Terminal and VS Code paste it
/// themselves and never send it.
#[must_use]
pub fn is_paste_shortcut(k: &KeyEvent) -> bool {
    k.kind != KeyEventKind::Release
        && k.modifiers - KeyModifiers::SHIFT == KeyModifiers::CONTROL
        && matches!(k.code, KeyCode::Char('v' | 'V'))
}

/// `msgs` with each paste shortcut replaced by a paste of `clipboard`'s text; with no
/// text the shortcut does nothing.
pub fn paste_shortcuts(msgs: Vec<Msg>, mut clipboard: impl FnMut() -> Option<String>) -> Vec<Msg> {
    msgs.into_iter()
        .filter_map(|m| {
            if matches!(&m, Msg::Key(k) if is_paste_shortcut(k)) {
                return clipboard().filter(|t| !t.is_empty()).map(Msg::Paste);
            }
            Some(m)
        })
        .collect()
}

/// A burst with at least this many printable characters is a paste.
pub const PASTE_MIN: usize = 8;

/// A burst this soon after a paste continues it (a paste the reader split in two).
pub const PASTE_TAIL: Duration = Duration::from_millis(100);

/// How long the reader waits for the rest of a burst that ends a line. A console
/// writes a paste in pieces, one per line (`ConPTY` sends each LF's `ctrl` as keys of
/// its own), so a short first line would otherwise look typed and submit.
pub const PASTE_GAP: Duration = Duration::from_millis(30);

/// How long the reader on Windows waits for the next key of a burst. A console writes
/// a key that needs `Shift` or `AltGr` (an upper-case letter, a Turkish Q `i`) as a
/// piece of its own, a moment after the keys before it, so a paste would otherwise
/// split into bursts of a few keys, each judged typed, and a line break alone would
/// submit (#315). A person types slower than this.
pub const KEY_GAP: Duration = Duration::from_millis(10);

/// Whether a burst may be the first piece of a paste: characters and then a line
/// break, which a person cannot type in one read. The reader then waits
/// [`PASTE_GAP`] for the rest before the burst is judged.
#[must_use]
#[allow(
    clippy::wildcard_enum_match_arm,
    reason = "crossterm's KeyCode: any other key means the burst was typed"
)]
pub fn may_continue(keys: &[KeyEvent]) -> bool {
    let mut seen_char = false;
    let mut ends_line = false;
    for k in keys {
        match k.code {
            KeyCode::Modifier(_) => {}
            KeyCode::Enter => ends_line = seen_char,
            KeyCode::Char('j') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                ends_line = seen_char;
            }
            KeyCode::Char(_) => {
                seen_char = true;
                ends_line = false;
            }
            _ => return false,
        }
    }
    ends_line
}

/// Groups the keys that were waiting together (a burst) into messages: a paste becomes
/// one [`Msg::Paste`], anything else stays keys. A person types one key at a time; a
/// terminal that cannot mark a paste (Windows) delivers it as one burst.
#[derive(Debug, Clone, Default)]
pub struct Paster {
    /// When the last paste was read.
    last_paste: Option<Instant>,
}

impl Paster {
    /// The messages for the keys of one burst, read at `now`. A burst is a paste when
    /// it holds only characters, `enter` and `tab`, and either has at least
    /// [`PASTE_MIN`] characters, has a character after an `enter`, or follows a paste
    /// within [`PASTE_TAIL`].
    pub fn burst(&mut self, keys: Vec<KeyEvent>, now: Instant) -> Vec<Msg> {
        if keys.is_empty() {
            return Vec::new();
        }
        let tail = self
            .last_paste
            .is_some_and(|t| now.saturating_duration_since(t) <= PASTE_TAIL);
        let Some(text) = pasted(&keys, tail) else {
            return keys.into_iter().map(Msg::Key).collect();
        };
        self.last_paste = Some(now);
        vec![Msg::Paste(text)]
    }
}

/// The text of `keys` when they are a paste.
#[allow(
    clippy::wildcard_enum_match_arm,
    reason = "crossterm's KeyCode: any other key means the burst was typed"
)]
fn pasted(keys: &[KeyEvent], tail: bool) -> Option<String> {
    let plain = |k: &KeyEvent| (k.modifiers - KeyModifiers::SHIFT).is_empty();
    // A pasted CR is a plain `enter`; a pasted LF reaches a console as `ctrl+j` or
    // `ctrl+enter` (`ConPTY`, conhost). CR, LF and CR LF are each one line break.
    let ctrl = |k: &KeyEvent| k.modifiers - KeyModifiers::SHIFT == KeyModifiers::CONTROL;
    let cr = |k: &KeyEvent| k.code == KeyCode::Enter && plain(k);
    let lf = |k: &KeyEvent| (k.code == KeyCode::Enter || k.code == KeyCode::Char('j')) && ctrl(k);
    let mut text = String::new();
    let mut printable = 0usize;
    let mut after_enter = false;
    let mut enter_then_char = false;
    let mut after_cr = false;
    for k in keys {
        // The console reports the `ctrl` of each pasted LF as a key of its own.
        if matches!(k.code, KeyCode::Modifier(_)) {
            continue;
        }
        if cr(k) || lf(k) {
            if !(after_cr && lf(k)) {
                text.push('\n');
            }
            after_cr = cr(k);
            after_enter = true;
            continue;
        }
        after_cr = false;
        if !plain(k) {
            return None;
        }
        match k.code {
            KeyCode::Char(c) => {
                text.push(c);
                printable += 1;
                enter_then_char |= after_enter;
            }
            KeyCode::Tab => text.push('\t'),
            _ => return None,
        }
    }
    let paste = printable >= PASTE_MIN || enter_then_char || (tail && !text.is_empty());
    paste.then_some(text)
}

/// Pasted text as one line, for an answer box: [`lines`] with spaces for its line
/// breaks.
#[must_use]
pub fn one_line(text: &str) -> String {
    lines(text).replace('\n', " ")
}

/// Pasted text for the message to Chef: it keeps its line breaks; tabs become spaces,
/// trailing line breaks and other control characters go.
#[must_use]
pub fn lines(text: &str) -> String {
    text.trim_end_matches(['\r', '\n'])
        .replace("\r\n", "\n")
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' => Some('\n'),
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode};

    use super::{
        Normaliser, PASTE_TAIL, Paster, Platform, may_continue, one_line, paste_shortcuts,
    };
    use crate::app::Msg;

    fn press(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, m, KeyEventKind::Press)
    }

    fn release(code: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, m, KeyEventKind::Release)
    }

    const ALTGR: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);

    #[test]
    fn releases_are_dropped_and_repeats_kept() {
        let mut n = Normaliser::new(Platform::Windows);
        let a = press(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(n.key(a), Some(a));
        let repeat =
            KeyEvent::new_with_kind(KeyCode::Char('a'), KeyModifiers::NONE, KeyEventKind::Repeat);
        assert_eq!(n.key(repeat), Some(repeat));
        assert_eq!(n.key(release(KeyCode::Char('a'), KeyModifiers::NONE)), None);
        assert_eq!(n.key(release(KeyCode::Enter, KeyModifiers::NONE)), None);
    }

    #[test]
    fn an_unmatched_release_of_a_character_is_an_alt_code() {
        let mut n = Normaliser::new(Platform::Windows);
        assert_eq!(
            n.key(release(KeyCode::Char('é'), KeyModifiers::ALT)),
            Some(press(KeyCode::Char('é'), KeyModifiers::NONE))
        );
        // A release whose character changed (shift let go first) is still a release.
        assert!(
            n.key(press(KeyCode::Char('!'), KeyModifiers::SHIFT))
                .is_some()
        );
        assert_eq!(n.key(release(KeyCode::Char('1'), KeyModifiers::NONE)), None);
        assert!(
            n.key(press(KeyCode::Char('A'), KeyModifiers::SHIFT))
                .is_some()
        );
        assert_eq!(n.key(release(KeyCode::Char('a'), KeyModifiers::NONE)), None);
        // Overlapping keys: both releases are matched.
        assert!(
            n.key(press(KeyCode::Char('x'), KeyModifiers::NONE))
                .is_some()
        );
        assert!(
            n.key(press(KeyCode::Char('y'), KeyModifiers::NONE))
                .is_some()
        );
        assert_eq!(n.key(release(KeyCode::Char('x'), KeyModifiers::NONE)), None);
        assert_eq!(n.key(release(KeyCode::Char('y'), KeyModifiers::NONE)), None);
        assert!(
            n.key(release(KeyCode::Char('§'), KeyModifiers::NONE))
                .is_some()
        );
    }

    /// conhost in raw mode sends `ctrl+v` as a key: it pastes the clipboard; an empty
    /// clipboard does nothing, and other keys pass.
    #[test]
    fn a_console_ctrl_v_pastes_the_clipboard() {
        let v = press(KeyCode::Char('v'), KeyModifiers::CONTROL);
        let a = press(KeyCode::Char('a'), KeyModifiers::NONE);
        assert_eq!(
            paste_shortcuts(vec![Msg::Key(a), Msg::Key(v)], || Some("bir\r\niki".into())),
            [Msg::Key(a), Msg::Paste("bir\r\niki".into())]
        );
        assert_eq!(paste_shortcuts(vec![Msg::Key(v)], || None), []);
        assert_eq!(
            paste_shortcuts(vec![Msg::Key(v)], || Some(String::new())),
            []
        );
        let up = release(KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(
            paste_shortcuts(vec![Msg::Key(up)], || Some("x".into())),
            [Msg::Key(up)]
        );
    }

    /// conhost keeps the press of `ctrl+v` and sends only its release, after the
    /// pasted keys; with `ctrl` let go first it has no modifier at all.
    #[test]
    fn the_release_of_the_paste_shortcut_types_nothing() {
        let mut n = Normaliser::new(Platform::Windows);
        assert_eq!(
            n.key(release(KeyCode::Char('v'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(n.key(release(KeyCode::Char('v'), KeyModifiers::NONE)), None);
    }

    /// conhost pastes on a Turkish Q keyboard: `i` comes as `ctrl+alt+i`, and the
    /// release of `ctrl+v` ends it. Recorded in a Windows 11 console.
    #[test]
    fn a_turkish_console_paste_keeps_every_i() {
        let mut n = Normaliser::new(Platform::Windows);
        let mut keys = Vec::new();
        for c in "birinci satir".chars() {
            let m = if c == 'i' { ALTGR } else { KeyModifiers::NONE };
            keys.extend(n.key(press(KeyCode::Char(c), m)));
            keys.extend(n.key(release(KeyCode::Char(c), m)));
        }
        keys.extend(n.key(release(KeyCode::Char('v'), KeyModifiers::CONTROL)));
        assert_eq!(
            Paster::default().burst(keys, Instant::now()),
            [Msg::Paste("birinci satir".into())]
        );
    }

    /// Risk 1: the `AltGr` characters of a Turkish Q keyboard.
    #[test]
    fn altgr_characters_are_typed_on_windows_and_untouched_on_unix() {
        for c in ['@', '\\', '{', '}', '[', ']', '|', '~', '#', '$', '€', 'i'] {
            let mut win = Normaliser::new(Platform::Windows);
            assert_eq!(
                win.key(press(KeyCode::Char(c), ALTGR)),
                Some(press(KeyCode::Char(c), KeyModifiers::NONE)),
                "{c}"
            );
            let mut unix = Normaliser::new(Platform::Unix);
            assert_eq!(
                unix.key(press(KeyCode::Char(c), ALTGR)),
                Some(press(KeyCode::Char(c), ALTGR)),
                "{c}"
            );
        }
    }

    #[test]
    fn control_shortcuts_keep_control() {
        for c in ['c', 'd', 't', 'l', 'b', 'e', 'o', 'u', 'a', 's'] {
            for platform in [Platform::Windows, Platform::Unix] {
                let mut n = Normaliser::new(platform);
                let k = press(KeyCode::Char(c), KeyModifiers::CONTROL);
                assert_eq!(n.key(k), Some(k), "ctrl+{c}");
            }
        }
    }

    fn typed(text: &str) -> Vec<KeyEvent> {
        text.chars()
            .map(|c| match c {
                '\n' => press(KeyCode::Enter, KeyModifiers::NONE),
                '\t' => press(KeyCode::Tab, KeyModifiers::NONE),
                c if c.is_uppercase() => press(KeyCode::Char(c), KeyModifiers::SHIFT),
                c => press(KeyCode::Char(c), KeyModifiers::NONE),
            })
            .collect()
    }

    /// Risk 2: pasted lines arrive as keys on Windows; their `enter`s must not submit.
    #[test]
    fn a_burst_with_lines_is_one_paste() {
        let now = Instant::now();
        let mut p = Paster::default();
        assert_eq!(
            p.burst(typed("a\nb\nc\n"), now),
            [Msg::Paste("a\nb\nc\n".into())]
        );
        let mut p = Paster::default();
        assert_eq!(
            p.burst(typed("Fix the login bug\n"), now),
            [Msg::Paste("Fix the login bug\n".into())],
            "a long line with its newline"
        );
    }

    /// A console delivers a pasted LF as `ctrl+j` (`ConPTY`) or `ctrl+enter`: still a
    /// line break of the paste, never a shortcut that makes the burst typed keys.
    #[test]
    fn a_console_line_feed_is_a_line_break() {
        let now = Instant::now();
        let ctrl = KeyModifiers::CONTROL;
        let mut keys = typed("first line\n");
        keys.push(press(KeyCode::Modifier(ModifierKeyCode::LeftControl), ctrl));
        keys.push(press(KeyCode::Char('j'), ctrl));
        keys.extend(typed("second"));
        keys.push(press(KeyCode::Enter, ctrl));
        keys.extend(typed("third"));
        assert_eq!(
            Paster::default().burst(keys, now),
            [Msg::Paste("first line\nsecond\nthird".into())],
            "CR LF is one line break"
        );
        let alone = vec![press(KeyCode::Char('j'), ctrl)];
        assert_eq!(
            Paster::default().burst(alone.clone(), now),
            alone.into_iter().map(Msg::Key).collect::<Vec<_>>(),
            "a typed ctrl+j stays a key"
        );
    }

    /// A console's first piece of a pasted short line waits for the rest; typed keys
    /// and a lone `enter` do not.
    #[test]
    fn a_line_and_its_break_may_continue() {
        assert!(may_continue(&typed("/layout\n")));
        let mut lf = typed("ls");
        lf.push(press(
            KeyCode::Modifier(ModifierKeyCode::LeftControl),
            KeyModifiers::CONTROL,
        ));
        lf.push(press(KeyCode::Enter, KeyModifiers::CONTROL));
        assert!(may_continue(&lf));
        assert!(!may_continue(&typed("\n")), "a lone enter is typed");
        assert!(!may_continue(&typed("ls")), "no line break yet");
        assert!(!may_continue(&typed("ls\nx")), "the line goes on");
        let mut arrow = typed("ls\n");
        arrow.push(press(KeyCode::Up, KeyModifiers::NONE));
        assert!(!may_continue(&arrow));
    }

    #[test]
    fn a_short_burst_stays_keys() {
        let now = Instant::now();
        let mut p = Paster::default();
        let keys = typed("ab");
        let msgs: Vec<Msg> = keys.iter().copied().map(Msg::Key).collect();
        assert_eq!(p.burst(keys, now), msgs);
        assert_eq!(
            p.burst(typed("fix\n"), now).len(),
            4,
            "a typed line and its enter"
        );
        let mut ctrl = typed("abcdefghij");
        ctrl.push(press(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(p.burst(ctrl, now).len(), 11, "a shortcut means typing");
        let mut arrows = typed("abcdefghij");
        arrows.push(press(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(p.burst(arrows, now).len(), 11);
    }

    #[test]
    fn the_tail_of_a_split_paste_is_pasted_too() {
        let now = Instant::now();
        let mut p = Paster::default();
        assert_eq!(p.burst(typed("first line\nsec"), now).len(), 1);
        assert_eq!(
            p.burst(typed("ond\n"), now + Duration::from_millis(5)),
            [Msg::Paste("ond\n".into())]
        );
        assert_eq!(
            p.burst(typed("x\n"), now + PASTE_TAIL * 3).len(),
            2,
            "later keys are typed"
        );
    }

    #[test]
    fn a_paste_becomes_one_line() {
        assert_eq!(one_line("a\nb\nc\n"), "a b c");
        assert_eq!(one_line("one\r\ntwo\r\n\r\n"), "one two");
        assert_eq!(one_line("tab\there\u{7}"), "tab here");
        assert_eq!(one_line("C:\\work @a #1"), "C:\\work @a #1");
    }
}
