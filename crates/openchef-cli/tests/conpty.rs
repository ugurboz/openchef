//! R6.6: the Windows twin of `pty.rs` (D-047). The real `openchef` binary on a pseudo
//! console (`ConPTY`), its screen kept by an emulator: the first-run offer, typing,
//! history, the `/` popup and `ctrl+c` twice, as on unix; and the two things only a
//! Windows console gets wrong: a pasted burst of lines and a resize.
#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "tests"
)]

use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use openchef_procs::conpty::{PseudoConsole, Spawn};

const ROWS: u16 = 30;
const COLS: u16 = 120;
const WAIT: Duration = Duration::from_secs(20);

/// One `openchef` process on its own pseudo console, its screen kept by an emulator.
struct Term {
    console: PseudoConsole,
    input: std::fs::File,
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
}

impl Term {
    fn spawn(home: &Path, cwd: &Path) -> Self {
        Self::spawn_with(home, cwd, Vec::new())
    }

    fn spawn_with(home: &Path, cwd: &Path, extra: Vec<(OsString, Option<OsString>)>) -> Self {
        let var =
            |k: &str, v: Option<&Path>| (OsString::from(k), v.map(|p| p.as_os_str().to_owned()));
        let mut console = PseudoConsole::spawn(&Spawn {
            program: PathBuf::from(env!("CARGO_BIN_EXE_openchef")),
            args: Vec::new(),
            dir: cwd.to_owned(),
            env: vec![
                var("OPENCHEF_HOME", Some(home)),
                var("NO_COLOR", None),
                // Not Windows Terminal: the console glyphs, as in conhost.
                var("WT_SESSION", None),
                var("TERM_PROGRAM", None),
            ]
            .into_iter()
            .chain(extra)
            .collect(),
            cols: COLS,
            rows: ROWS,
        })
        .unwrap();
        let input = console.take_input().unwrap();
        let mut output = console.take_output().unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(
            ROWS.try_into().unwrap(),
            COLS.try_into().unwrap(),
            0,
        )));
        let sink = Arc::clone(&screen);
        let raw = Arc::new(Mutex::new(Vec::new()));
        let raw_sink = Arc::clone(&raw);
        drop(std::thread::spawn(move || {
            let mut buf = [0_u8; 4096];
            // Ends when the console closes its output (EOF or a broken pipe).
            while let Ok(n) = output.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw_sink.lock().unwrap().extend_from_slice(&buf[..n]);
                sink.lock().unwrap().process(&buf[..n]);
            }
        }));
        Self {
            console,
            input,
            screen,
            raw,
        }
    }

    fn contents(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Sends bytes as one write, then lets the TUI read them.
    fn send(&mut self, bytes: &str) {
        self.input.write_all(bytes.as_bytes()).unwrap();
        self.input.flush().unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }

    /// Types `text` one key at a time.
    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.send(&c.to_string());
        }
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.console.resize(cols, rows).unwrap();
        self.screen
            .lock()
            .unwrap()
            .set_size(rows.try_into().unwrap(), cols.try_into().unwrap());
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

    fn exits_ok(self) {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(code) = self.console.try_wait().unwrap() {
                assert_eq!(code, 0, "the screen:\n{}", self.contents());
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

/// A home with one Claude agent and no quota probes, ready for the TUI.
fn configured_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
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
    home
}

#[test]
fn first_run_offers_to_create_the_configuration() {
    let home = tempfile::tempdir().unwrap();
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
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap(); // not a git repository: a tracked folder
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("type a request, or / for commands");
    t.wait_for("folder — changes tracked by OpenChef");

    // No prefix key: letters go straight to the input, once each (Windows also
    // reports every release).
    t.typed("hello");
    t.wait_for("› hello");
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

/// R6.6 risks 2 and 4: three pasted lines arrive as one burst and become one line in
/// the input, starting nothing; a resize redraws at the window's size.
#[test]
fn a_pasted_burst_and_a_resize() {
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("type a request, or / for commands");

    t.send("first line\r\nsecond line\r\nthird\r\n");
    t.wait_for("› first line second line third");
    std::thread::sleep(Duration::from_secs(1));
    let s = t.contents();
    assert!(
        s.contains("› first line second line third") && s.contains("no agent is running"),
        "the paste started nothing; the screen:\n{s}"
    );
    t.send("\x15");
    t.wait_gone("› first line");

    t.resize(100, 24);
    t.typed("x");
    let s = t.wait_for("› x");
    assert!(
        s.lines().all(|l| l.chars().count() <= 100),
        "drawn at the new width; the screen:\n{s}"
    );
    t.send("\x03");
    t.send("\x03");
    t.exits_ok();
    assert!(
        !home.path().join("history").exists()
            || std::fs::read_to_string(home.path().join("history"))
                .unwrap()
                .is_empty(),
        "nothing was submitted"
    );
}

/// TEMPORARY (#144): what the TUI's input thread reads for a paste, and the screen.
#[test]
fn zz_paste_probe() {
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let trace = home.path().join("trace.txt");
    let mut t = Term::spawn_with(
        home.path(),
        cwd.path(),
        vec![(
            OsString::from("OPENCHEF_TUI_TRACE"),
            Some(trace.clone().into_os_string()),
        )],
    );
    t.wait_for("type a request, or / for commands");
    t.wait_for("folder — changes tracked by OpenChef");
    let mark = t.raw.lock().unwrap().len();
    t.send("first line second line");
    std::thread::sleep(Duration::from_secs(2));
    let bytes = t.raw.lock().unwrap()[mark..].to_vec();
    let sent = String::from_utf8_lossy(&bytes).escape_debug().to_string();
    let pasted = t.contents();
    t.send("Z");
    std::thread::sleep(Duration::from_secs(1));
    let z = t.contents();
    let read = std::fs::read_to_string(&trace).unwrap_or_default();
    panic!(
        "paste probe:\n### read\n{read}\n### bytes\n{sent}\n### pasted\n{pasted}\n### then Z\n{z}"
    );
}
