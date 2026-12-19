//! Copying to the clipboard. On a Mac that is the user's own, `pbcopy` does it in every
//! terminal: Terminal.app ignores OSC 52 (#624). Elsewhere OSC 52, which reaches the
//! clipboard of the machine the terminal runs on, also over ssh; a terminal that does not
//! support it ignores the sequence.

use std::process::Stdio;

use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

use crate::app::Msg;

/// Whether the TUI runs on the Mac the user sits at, not over ssh.
pub(crate) fn on_this_mac() -> bool {
    cfg!(target_os = "macos")
        && ["SSH_CONNECTION", "SSH_TTY"]
            .iter()
            .all(|v| std::env::var_os(v).is_none())
}

/// Copies `text` with `pbcopy` in its own task; what came of it reaches the user through
/// `back`.
pub(crate) fn spawn_pbcopy(text: String, back: mpsc::Sender<Msg>) {
    drop(tokio::spawn(async move {
        let msg = match pbcopy(&text).await {
            Ok(()) => Msg::Copied("copied Chef's message".to_owned()),
            Err(e) => Msg::Failed(format!("could not copy: {e}")),
        };
        // The TUI may have closed meanwhile; then nobody reads it.
        let _read = back.send(msg).await;
    }));
}

async fn pbcopy(text: &str) -> std::io::Result<()> {
    let mut child = tokio::process::Command::new("/usr/bin/pbcopy")
        // Without a UTF-8 locale it reads the bytes as Mac Roman.
        .env("LC_ALL", "en_US.UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut to) = child.stdin.take() {
        to.write_all(text.as_bytes()).await?;
    }
    let status = child.wait().await?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("pbcopy ended with {status}")))
    }
}

/// The OSC 52 sequence that puts `text` on the clipboard.
#[must_use]
pub fn osc52(text: &str) -> String {
    format!("\u{1b}]52;c;{}\u{7}", base64(text.as_bytes()))
}

/// Standard base64 with padding (RFC 4648): the only encoding OSC 52 takes.
fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ABC[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{base64, osc52};

    #[test]
    fn base64_matches_rfc_4648() {
        for (raw, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
            ("çay ☕", "w6dheSDimJU="),
        ] {
            assert_eq!(base64(raw.as_bytes()), want, "{raw}");
        }
    }

    #[test]
    fn osc52_wraps_the_text() {
        assert_eq!(osc52("hi"), "\u{1b}]52;c;aGk=\u{7}");
    }
}
