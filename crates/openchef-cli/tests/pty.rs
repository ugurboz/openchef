//! D-047: the real `openchef` binary in a real terminal. `TestBackend` frames prove
//! what is drawn; this proves what a user gets: raw mode, key decoding, the first-run
//! offer, typing without a prefix key, history, the `/` popup and `ctrl+c` twice.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "tests"
)]

use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ROWS: u16 = 30;
const COLS: u16 = 120;
const WAIT: Duration = Duration::from_secs(20);

/// One `openchef` process on its own pseudo-terminal, its screen kept by an emulator.
struct Term {
    master: std::fs::File,
    screen: Arc<Mutex<vt100::Parser>>,
    child: Child,
}

impl Term {
    fn spawn(home: &Path, cwd: &Path) -> Self {
        let size = nix::pty::Winsize {
            ws_row: ROWS,
            ws_col: COLS,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = nix::pty::openpty(Some(&size), None).unwrap();
        let slave: OwnedFd = pty.slave;
        let child = Command::new(env!("CARGO_BIN_EXE_openchef"))
            .current_dir(cwd)
            .env("OPENCHEF_HOME", home)
            .env("TERM", "xterm-256color")
            .env_remove("NO_COLOR")
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave))
            .spawn()
            .unwrap();
        let master = std::fs::File::from(pty.master);
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            ROWS.try_into().unwrap(),
            COLS.try_into().unwrap(),
            0,
        )));
        let mut reader = master.try_clone().unwrap();
        let sink = Arc::clone(&screen);
        drop(std::thread::spawn(move || {
            let mut buf = [0_u8; 4096];
            // Ends when the child closes the terminal (EOF, or EIO on macOS).
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().process(&buf[..n]);
            }
        }));
        Self {
            master,
            screen,
            child,
        }
    }

    fn contents(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Sends bytes as typed, then lets the TUI read them as separate keys.
    fn send(&mut self, bytes: &str) {
        self.master.write_all(bytes.as_bytes()).unwrap();
        self.master.flush().unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.send(&c.to_string());
        }
    }

    fn wait_for(&self, needle: &str) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let s = self.contents();
            if s.contains(needle) {
                return s;
            }
            assert!(
                Instant::now() < deadline,
                "never showed {needle:?}; the screen:\n{s}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn wait_gone(&self, needle: &str) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            let s = self.contents();
            if !s.contains(needle) {
                return s;
            }
            assert!(
                Instant::now() < deadline,
                "still shows {needle:?}; the screen:\n{s}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn exits_ok(mut self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "{status}; the screen:\n{}",
                    self.contents()
                );
                return;
            }
            assert!(
                Instant::now() < deadline,
                "never exited; the screen:\n{}",
                self.contents()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// A home short enough for a socket path (macOS allows 103 bytes).
fn short_home() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("och")
        .tempdir_in("/tmp")
        .unwrap()
}

/// Stops the daemon the TUI started, whatever the test did.
struct Daemon(PathBuf);

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(
            Command::new(env!("CARGO_BIN_EXE_openchef"))
                .args(["daemon", "stop"])
                .env("OPENCHEF_HOME", &self.0)
                .output(),
        );
    }
}

#[test]
fn first_run_offers_to_create_the_configuration() {
    let home = short_home();
    let cwd = tempfile::tempdir().unwrap();
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("OpenChef is not set up yet");
    t.wait_for("Create it now? [Y/n]");
    t.send("n\r");
    t.wait_for("Run `openchef init` when you are ready.");
    t.exits_ok();
    assert!(
        !home.path().join("config.toml").exists(),
        "declining writes nothing"
    );
}

#[test]
fn typing_history_popup_and_leaving_work_like_claude_code() {
    let home = short_home();
    let _daemon = Daemon(home.path().to_owned());
    std::fs::write(
        home.path().join("config.toml"),
        r#"
[pools.claude]
provider = "anthropic"
billing = "subscription"
plan_tier = "pro"

[agents.sonnet]
runtime = "claude"
model = "sonnet"
pool = "claude"
tier = "standard"

[quota]
probes = false
"#,
    )
    .unwrap();
    let cwd = tempfile::tempdir().unwrap(); // not a git repository
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("type a request, or / for commands");
    t.wait_for("⚠ not a git repository — cd into a project");

    // No prefix key: letters go straight to the input.
    t.typed("hello");
    t.wait_for("› hello");
    t.send("\r");
    let s = t.wait_for("cd into a project and run openchef there");
    assert!(
        s.contains("› hello"),
        "a refused request stays in the input:\n{s}"
    );
    t.send("\x15"); // ctrl+u
    t.wait_gone("› hello");

    // A command is kept in the history; ↑ brings it back.
    t.typed("/layout tabs");
    t.send("\r");
    t.wait_for("layout: tabs");
    t.send("\x1b[A");
    t.wait_for("› /layout tabs");
    t.send("\x15");

    // The `/` popup: arrows move its selection, esc hides it.
    t.typed("/m");
    t.wait_for("›/mode");
    t.send("\x1b[B");
    t.wait_for("›/model");
    t.send("\x1b");
    t.wait_gone("›/model");
    t.send("\x15");

    // ctrl+c once warns, twice leaves; the daemon keeps running.
    t.send("\x03");
    t.wait_for("press ctrl+c again to exit");
    t.send("\x03");
    t.exits_ok();
    let history = std::fs::read_to_string(home.path().join("history")).unwrap();
    assert_eq!(history.lines().collect::<Vec<_>>(), ["/layout tabs"]);
}
