//! Keys per focus (D-047): a key goes to an open box first, then to the region with
//! the focus (the input, the agents, the task list or the opened task).

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use openchef_config::Layout;

use crate::app::{App, Cmd, Focus, QUIT_HINT, QUIT_WINDOW};

/// Keys in a box's first moments are dropped: they were meant for the input.
const BOX_DEAF: time::Duration = time::Duration::milliseconds(500);

impl App {
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    pub(crate) fn key(&mut self, k: KeyEvent) -> Vec<Cmd> {
        if k.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let quit_key = ctrl
            && (k.code == KeyCode::Char('c')
                || (k.code == KeyCode::Char('d') && self.input.text().is_empty()));
        if !quit_key {
            self.quit_armed = None;
        }
        if quit_key {
            return self.quit_key();
        }
        if self.clis_open && k.code == KeyCode::Esc {
            self.clis_open = false;
            return Vec::new();
        }
        if self.clis_open && self.modal.is_none() && self.popup.is_none() {
            // Typed text still goes to the input.
            if self.input.text().is_empty() {
                match k.code {
                    KeyCode::Char(' ') => return self.switch_cli(self.cli_at),
                    KeyCode::Enter => {
                        self.toggle_cli(self.cli_at);
                        return Vec::new();
                    }
                    _ => {}
                }
            }
            let by = match k.code {
                KeyCode::Up | KeyCode::Down => Some(1),
                KeyCode::PageUp | KeyCode::PageDown => Some(3),
                _ => None,
            };
            if let Some(by) = by {
                self.scroll_clis(matches!(k.code, KeyCode::Up | KeyCode::PageUp), by);
                return Vec::new();
            }
        }
        // A box is drawn over a popup: the keys are the box's (#704).
        if self.popup.is_some() && self.modal.is_none() {
            self.popup_key(k.code);
            // A letter that closes the box is also typed, so `/quota` after `/chef` runs (#361).
            let typed = matches!(k.code, KeyCode::Char(_))
                && !ctrl
                && !k.modifiers.contains(KeyModifiers::ALT);
            if self.popup.is_some() || !typed {
                return Vec::new();
            }
        }
        if k.code == KeyCode::BackTab && self.modal.is_none() {
            self.cycle_permissions();
            return Vec::new();
        }
        if ctrl && self.modal.is_none() {
            match k.code {
                KeyCode::Char('s') => return self.open_quick(),
                KeyCode::Char('t') => {
                    self.toggle_mode();
                    return Vec::new();
                }
                KeyCode::Char('l') => {
                    self.set_layout(next_layout(self.layout));
                    return Vec::new();
                }
                KeyCode::Char('b') => {
                    self.side = !self.side;
                    return Vec::new();
                }
                // On a typed line ctrl+e moves to its end, as in a shell.
                KeyCode::Char('e')
                    if self.focus != Focus::Input || self.input.text().is_empty() =>
                {
                    return self.show_happenings();
                }
                KeyCode::Char('o') => {
                    return self.toggle_debate();
                }
                _ => {}
            }
        }
        if self.modal.is_some() {
            if self.since(self.modal_opened).is_some_and(|d| d < BOX_DEAF) {
                return Vec::new(); // typed before the box appeared
            }
            return self.modal_key(k);
        }
        // Every printable key belongs to the input, whatever is focused (D-047).
        let typed =
            matches!(k.code, KeyCode::Char(_)) && !ctrl && !k.modifiers.contains(KeyModifiers::ALT);
        if self.focus != Focus::Input && typed {
            self.focus = Focus::Input;
        }
        match self.focus {
            Focus::Agents => self.agents_key(k.code),
            Focus::List => self.list_key(k.code),
            Focus::Task => {
                self.task_key(k.code);
                Vec::new()
            }
            Focus::Input => self.input_key(k),
        }
    }

    /// `ctrl+c` (or `ctrl+d` on an empty input): close a box, clear the input, or —
    /// pressed twice — leave. Leaving never stops work (§3).
    fn quit_key(&mut self) -> Vec<Cmd> {
        if self.popup.take().is_some() {
            return Vec::new();
        }
        if self.modal.is_some() {
            self.dismiss_modal();
            return Vec::new();
        }
        if !self.input.text().is_empty() {
            self.input.set("");
            self.quit_armed = None;
            return Vec::new();
        }
        let armed = self.quit_armed.is_some()
            && self.since(self.quit_armed).is_none_or(|d| d <= QUIT_WINDOW);
        if armed {
            self.quit = true;
        } else {
            self.quit_armed = Some(self.now.unwrap_or(time::OffsetDateTime::UNIX_EPOCH));
            self.notice = Some(QUIT_HINT.to_owned());
        }
        Vec::new()
    }

    /// A key while a box is open: the arrows and page keys scroll one that does not fit;
    /// any other key, or any key on one that fits, closes it.
    /// The mouse wheel over the popup; it never closes one.
    pub(crate) fn scroll_popup(&mut self, up: bool) {
        const NOTCH: usize = 3;
        let (last, _) = self.popup_scroll.get();
        if let Some(p) = self.popup.as_mut() {
            p.scroll = if up {
                p.scroll.saturating_sub(NOTCH)
            } else {
                (p.scroll + NOTCH).min(last)
            };
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: every key without a scroll binding closes the box"
    )]
    fn popup_key(&mut self, code: KeyCode) {
        let (last, page) = self.popup_scroll.get();
        let Some(p) = self.popup.as_mut() else {
            return;
        };
        let to = match code {
            _ if last == 0 => None,
            KeyCode::Up => Some(p.scroll.saturating_sub(1)),
            KeyCode::Down => Some(p.scroll.saturating_add(1)),
            KeyCode::PageUp => Some(p.scroll.saturating_sub(page)),
            KeyCode::PageDown => Some(p.scroll.saturating_add(page)),
            KeyCode::Home => Some(0),
            KeyCode::End => Some(last),
            _ => None,
        };
        match to {
            Some(to) => p.scroll = to.min(last),
            None => self.popup = None,
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn list_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        match code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                if self.selected + 1 < self.tasks.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Enter | KeyCode::Right => return self.open(),
            KeyCode::Tab if self.opened.is_some() => self.focus = Focus::Task,
            KeyCode::Tab | KeyCode::Esc => {
                self.focus = Focus::Input;
                self.work = false;
            }
            _ => {}
        }
        Vec::new()
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn task_key(&mut self, code: KeyCode) {
        let page = self.page();
        let Some(o) = self.opened.as_mut() else {
            self.focus = Focus::List;
            return;
        };
        let max = if let Some(r) = &o.report {
            crate::report::lines(r).len()
        } else if o.decisions {
            o.detail.as_ref().map_or(0, |d| d.chef.len().max(1))
        } else if o.debate {
            o.detail
                .as_ref()
                .map_or(0, |d| crate::debate::lines(d).len())
        } else {
            o.transcript.len()
        };
        match code {
            KeyCode::Left => self.focus = Focus::List,
            KeyCode::Esc | KeyCode::Tab => self.focus = Focus::Input,
            KeyCode::Up => o.back = (o.back + 1).min(max),
            KeyCode::Down => o.back = o.back.saturating_sub(1),
            KeyCode::PageUp => o.back = (o.back + page).min(max),
            KeyCode::PageDown => o.back = o.back.saturating_sub(page),
            KeyCode::Home => o.back = max,
            KeyCode::End => o.back = 0,
            _ => {}
        }
    }

    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "crossterm's KeyCode: keys without a binding do nothing"
    )]
    fn agents_key(&mut self, code: KeyCode) -> Vec<Cmd> {
        let count = self.agents().len();
        let at = self.cell_index(count);
        match code {
            KeyCode::Left | KeyCode::Up => {
                self.cell = at.saturating_sub(1);
            }
            KeyCode::Right | KeyCode::Down => {
                self.cell = (at + 1).min(count.saturating_sub(1));
            }
            // The strip under the conversation opens the board, the board one agent.
            KeyCode::Enter if count > 0 && !self.board => self.board = true,
            KeyCode::Enter if count > 0 => self.zoom = true,
            KeyCode::Esc if self.zoom => self.zoom = false,
            KeyCode::Esc => {
                self.board = false;
                self.focus = Focus::Input;
            }
            KeyCode::Tab => self.focus = Focus::List,
            _ => {}
        }
        Vec::new()
    }
}

/// The layout `ctrl+l` switches to.
const fn next_layout(l: Layout) -> Layout {
    match l {
        Layout::Grid => Layout::Tabs,
        Layout::Tabs => Layout::List,
        Layout::List => Layout::Grid,
    }
}
