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
}

impl Term {
    fn spawn(home: &Path, cwd: &Path) -> Self {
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
            ],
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
        drop(std::thread::spawn(move || {
            let mut buf = [0_u8; 4096];
            // Ends when the console closes its output (EOF or a broken pipe).
            while let Ok(n) = output.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().process(&buf[..n]);
            }
        }));
        Self {
            console,
            input,
            screen,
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

/// TEMPORARY (#144): the input records `ConPTY` makes of typed and of pasted text.
#[allow(clippy::format_push_string, reason = "temporary probe")]
#[test]
fn zz_paste_probe() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("keys.txt");
    let script = format!(
        "$f = '{}'; while ($true) {{ $k = $Host.UI.RawUI.ReadKey('NoEcho,IncludeKeyDown,IncludeKeyUp'); Add-Content $f (\"vk={{0}} ch={{1}} state={{2}} down={{3}}\" -f $k.VirtualKeyCode, [int]$k.Character, $k.ControlKeyState, $k.KeyDown) }}",
        log.display()
    );
    let ps = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut console = PseudoConsole::spawn(&Spawn {
        program: ps,
        args: vec!["-NoProfile".into(), "-Command".into(), script.into()],
        dir: dir.path().to_owned(),
        env: Vec::new(),
        cols: COLS,
        rows: ROWS,
    })
    .unwrap();
    let mut input = console.take_input().unwrap();
    let mut output = console.take_output().unwrap();
    drop(std::thread::spawn(move || {
        let mut buf = [0_u8; 4096];
        while let Ok(n) = output.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    }));
    std::thread::sleep(Duration::from_secs(5));
    let mut report = String::new();
    for (name, text) in [("typed", "a"), ("pasted", "bc d\r\ne\nf\r")] {
        input.write_all(text.as_bytes()).unwrap();
        input.flush().unwrap();
        std::thread::sleep(Duration::from_secs(2));
        report.push_str(&format!(
            "\n### {name}\n{}",
            std::fs::read_to_string(&log).unwrap_or_default()
        ));
        drop(std::fs::write(&log, ""));
    }
    drop(console);
    panic!("paste probe:{report}");
}
