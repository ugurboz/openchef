//! The Windows console as the TUI needs it (R6.6, D-058): whether standard input is a
//! console at all, and text a console program wrote in the console's code page. On
//! other systems standard input is taken as a terminal and output as UTF-8.

/// Whether standard input is a console the TUI can read keys from. On Windows it is
/// not under Git Bash's mintty without a pseudo console, where input arrives through a
/// pipe the TUI cannot read keys from; elsewhere this is always `true`.
#[must_use]
pub fn stdin_is_console() -> bool {
    #[cfg(windows)]
    {
        windows::stdin_is_console()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Text a console program printed: UTF-8 when it is valid UTF-8, otherwise (Windows)
/// decoded from the console's output code page, as `cmd` and most console programs
/// write it. Invalid bytes become `U+FFFD`.
#[must_use]
pub fn decode_output(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => {
            #[cfg(windows)]
            {
                windows::decode(bytes, windows::output_code_page())
            }
            #[cfg(not(windows))]
            {
                String::from_utf8_lossy(bytes).into_owned()
            }
        }
    }
}

/// The text on the clipboard, for a `ctrl+v` the console passed on as a key (conhost
/// does in raw mode). `None` without text, when another program holds the clipboard,
/// and on other systems, whose terminals paste themselves.
#[must_use]
pub fn clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        windows::clipboard_text()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Decodes `bytes` from Windows code page `code_page` (857 is Turkish OEM); invalid
/// sequences become `U+FFFD`. An unknown code page gives the lossy UTF-8 reading.
#[cfg(windows)]
#[must_use]
pub fn decode_code_page(bytes: &[u8], code_page: u32) -> String {
    windows::decode(bytes, code_page)
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;

    use windows_sys::Win32::Globalization::{GetOEMCP, MultiByteToWideChar};
    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, GetConsoleMode, GetConsoleOutputCP, GetStdHandle, STD_INPUT_HANDLE,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    pub(super) fn clipboard_text() -> Option<String> {
        // Another program may hold the clipboard for a moment.
        let mut open = false;
        for _ in 0..10 {
            // SAFETY: a null owner opens the clipboard for this thread; it is closed
            // below on every path that opened it.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                open = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !open {
            return None;
        }
        let text = unicode_text();
        // SAFETY: this thread opened the clipboard above. A failed close leaves
        // nothing to undo, so its result is not needed.
        let _closed = unsafe { CloseClipboard() };
        text
    }

    /// The clipboard's `CF_UNICODETEXT`, up to its first NUL; the clipboard is open.
    fn unicode_text() -> Option<String> {
        // SAFETY: the clipboard is open on this thread; the handle stays the
        // clipboard's and is not freed here.
        let handle = unsafe { GetClipboardData(u32::from(CF_UNICODETEXT)) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is the clipboard's global memory; this only queries it.
        let bytes = unsafe { GlobalSize(handle) };
        // SAFETY: the same handle, locked until the GlobalUnlock below.
        let ptr = unsafe { GlobalLock(handle) }.cast::<u16>();
        if ptr.is_null() {
            return None;
        }
        // SAFETY: GlobalLock gives `bytes` readable bytes at `ptr`, and global memory
        // is aligned for u16; the slice is dropped before the unlock.
        let units = unsafe { std::slice::from_raw_parts(ptr, bytes / 2) };
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        let text = String::from_utf16_lossy(units.get(..end).unwrap_or(units));
        // SAFETY: the lock taken above. Its result only says whether the memory is
        // still locked by someone else, which changes nothing here.
        let _unlocked = unsafe { GlobalUnlock(handle) };
        Some(text)
    }

    pub(super) fn stdin_is_console() -> bool {
        // SAFETY: GetStdHandle has no preconditions; a null or invalid handle makes
        // GetConsoleMode fail, which is the answer.
        let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut mode: CONSOLE_MODE = 0;
        // SAFETY: `mode` is a valid out pointer; the handle is only queried.
        unsafe { GetConsoleMode(handle, &raw mut mode) != 0 }
    }

    /// The console's output code page; the OEM code page without a console.
    pub(super) fn output_code_page() -> u32 {
        // SAFETY: GetConsoleOutputCP has no preconditions.
        let cp = unsafe { GetConsoleOutputCP() };
        if cp != 0 {
            return cp;
        }
        // SAFETY: GetOEMCP has no preconditions.
        unsafe { GetOEMCP() }
    }

    pub(super) fn decode(bytes: &[u8], code_page: u32) -> String {
        let lossy = || String::from_utf8_lossy(bytes).into_owned();
        if bytes.is_empty() {
            return String::new();
        }
        let Ok(len) = i32::try_from(bytes.len()) else {
            return lossy();
        };
        // SAFETY: `bytes` is valid for `len` bytes; a null output asks for the size.
        let wide = unsafe {
            MultiByteToWideChar(code_page, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0)
        };
        let Ok(size) = usize::try_from(wide) else {
            return lossy();
        };
        if size == 0 {
            return lossy();
        }
        let mut out = vec![0_u16; size];
        // SAFETY: `out` is writable for `wide` UTF-16 units, the size asked above.
        let written = unsafe {
            MultiByteToWideChar(code_page, 0, bytes.as_ptr(), len, out.as_mut_ptr(), wide)
        };
        match usize::try_from(written) {
            Ok(n) if n > 0 => String::from_utf16_lossy(out.get(..n).unwrap_or(&out)),
            _ => lossy(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::decode_output;

    #[test]
    fn utf8_output_is_kept() {
        assert_eq!(decode_output("ğşı İ ✓".as_bytes()), "ğşı İ ✓");
        assert_eq!(decode_output(b""), "");
    }

    /// Risk 10: `cmd` writes Turkish letters in OEM code page 857, not UTF-8.
    #[cfg(windows)]
    #[test]
    fn oem_857_output_is_decoded() {
        // "ğşı İ" in code page 857.
        let bytes = [0xA7, 0x9F, 0x8D, b' ', 0x98];
        assert_eq!(super::decode_code_page(&bytes, 857), "ğşı İ");
        assert_eq!(super::decode_code_page(b"plain", 857), "plain");
    }
}
