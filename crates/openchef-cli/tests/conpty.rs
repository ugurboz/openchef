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
        Self::spawn_on_path(home, cwd, None)
    }

    /// [`Term::spawn`] with `PATH` set to `path` alone, when given.
    fn spawn_on_path(home: &Path, cwd: &Path, path: Option<&Path>) -> Self {
        let var =
            |k: &str, v: Option<&Path>| (OsString::from(k), v.map(|p| p.as_os_str().to_owned()));
        let mut env = vec![
            var("OPENCHEF_HOME", Some(home)),
            var("NO_COLOR", None),
            // Not Windows Terminal: the console glyphs, as in conhost.
            var("WT_SESSION", None),
            var("TERM_PROGRAM", None),
        ];
        env.extend(path.map(|p| var("PATH", Some(p))));
        let mut console = PseudoConsole::spawn(&Spawn {
            program: PathBuf::from(env!("CARGO_BIN_EXE_openchef")),
            args: Vec::new(),
            dir: cwd.to_owned(),
            env,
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

    /// Presses and releases the left button on the first `label` the screen shows.
    fn click(&mut self, label: &str) {
        let s = self.contents();
        let (row, before) = s
            .lines()
            .enumerate()
            .find_map(|(y, l)| Some((y + 1, l.split_once(label)?.0)))
            .unwrap();
        let col = before.chars().count() + 1;
        self.send(&format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m"));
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

/// #163: yes to the first-run offer runs `init`, whose own questions must read the
/// keys typed next. `agy` on `PATH` is a copy of `openchef`: its `--version` succeeds,
/// so detection finds one usable CLI without a real one installed.
#[test]
fn first_run_yes_reads_the_init_answers() {
    let home = tempfile::tempdir().unwrap();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_openchef"), bin.path().join("agy.exe")).unwrap();
    let mut t = Term::spawn_on_path(home.path(), cwd.path(), Some(bin.path()));
    t.wait_for("Create it now? [Y/n]");
    t.send("y\r");
    t.wait_for("Choose [1]:");
    t.send("\r");
    t.wait_for("Use these limits? [Y/n]");
    t.send("n\r");
    t.wait_for("plan) [");
    t.send("\r");
    t.wait_for("Chef's reserve in %");
    t.send("\r");
    wait_for_file(&home.path().join("config.toml"), "probes = true");
    // The TUI starts the daemon next: a stop before that finds none and leaves it running.
    wait_until_running(home.path());
}

/// Waits until the file at `path` holds `needle`.
fn wait_for_file(path: &Path, needle: &str) {
    let deadline = Instant::now() + WAIT;
    while !std::fs::read_to_string(path).is_ok_and(|s| s.contains(needle)) {
        assert!(
            Instant::now() < deadline,
            "{} never held {needle:?}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn typing_history_popup_and_leaving_work_like_claude_code() {
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap(); // not a git repository: a tracked folder
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("talk to Chef, or / for commands");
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

/// What `openchef` saved as typed history in `home`, line by line.
fn history(home: &Path) -> Vec<String> {
    std::fs::read_to_string(home.join("history"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// R6.6 risks 2 and 4: pasted lines arrive as one burst and become one line in the
/// input, submitting nothing until `enter` is typed; a resize redraws at the window's
/// size. The submitted history is the oracle for the input, not the emulated screen.
#[test]
fn a_pasted_burst_and_a_resize() {
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("talk to Chef, or / for commands");
    t.wait_for("nothing running");

    // A clipboard's CR LF line ends; under ConPTY each LF is ctrl+enter.
    t.send("/layout\r\ntabs\r\n");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        history(home.path()),
        Vec::<String>::new(),
        "the paste submitted nothing"
    );
    t.send("\r");
    t.wait_for("layout: tabs");
    assert_eq!(
        history(home.path()),
        ["/layout tabs"],
        "one line in the input"
    );

    // The header's right end is past column 100 until the TUI redraws at 100.
    t.resize(100, 24);
    t.wait_for("New chat");
    t.send("\x03");
    t.send("\x03");
    t.exits_ok();
}

/// #315: a console writes a key that needs `Shift` or `AltGr` as a piece of its own, a
/// moment after the keys before it. A pasted line ending in such a key (an upper-case
/// letter on any layout, `i` on a Turkish Q one) is still one paste with its break.
#[test]
fn a_paste_with_shifted_keys_at_line_ends() {
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let mut t = Term::spawn(home.path(), cwd.path());
    t.wait_for("talk to Chef, or / for commands");
    t.wait_for("nothing running");

    t.send("/xq iB\r\nuC\r\nab");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        history(home.path()),
        Vec::<String>::new(),
        "the paste submitted nothing"
    );
    t.send("\r");
    wait_for_file(&home.path().join("history"), "/xq");
    assert_eq!(
        history(home.path()),
        ["/xq iB uC ab"],
        "one line in the input"
    );
    t.send("\x03");
    t.send("\x03");
    t.exits_ok();
}

/// `openchef daemon <verb>` in `home`: its exit code (`status` gives 3 when stopped).
fn daemon(home: &Path, verb: &str) -> Option<i32> {
    Command::new(env!("CARGO_BIN_EXE_openchef"))
        .args(["daemon", verb])
        .env("OPENCHEF_HOME", home)
        .output()
        .unwrap()
        .status
        .code()
}

/// The daemon in `home` runs, or the test fails after [`WAIT`].
fn wait_until_running(home: &Path) {
    let deadline = Instant::now() + WAIT;
    while daemon(home, "status") != Some(0) {
        assert!(Instant::now() < deadline, "the daemon never started");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// #606: a daemon stopped with the TUI open stays stopped until the user clicks
/// **Start it** or types `/start`, and `ctrl+c` twice leaves while it is stopped.
#[test]
fn a_stopped_daemon_starts_only_when_asked() {
    let home = configured_home();
    let _daemon = Daemon(home.path().to_owned());
    let cwd = tempfile::tempdir().unwrap();
    let mut t = Term::spawn(home.path(), cwd.path());
    // Connected: before that, a stop finds no daemon and the TUI starts one after it.
    t.wait_for("Chef idle");

    assert_eq!(daemon(home.path(), "stop"), Some(0));
    t.wait_for("Start it");
    // Several redials pass; none of them may start it.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(daemon(home.path(), "status"), Some(3), "it stays stopped");

    t.click("Start it");
    wait_until_running(home.path());
    t.wait_for("Chef idle");

    assert_eq!(daemon(home.path(), "stop"), Some(0));
    t.wait_for("Start it");
    t.typed("/start");
    t.send("\r");
    wait_until_running(home.path());
    t.wait_for("Chef idle");

    assert_eq!(daemon(home.path(), "stop"), Some(0));
    t.wait_for("Start it");
    t.send("\x03");
    t.wait_for("press ctrl+c again to exit");
    t.send("\x03");
    t.exits_ok();
    assert_eq!(
        daemon(home.path(), "status"),
        Some(3),
        "leaving starts none"
    );
}
