//! Starting the daemon in the background.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use openchef_api::{Client, InitializeResult};

use crate::Error;

/// A daemon process to start in the background.
#[derive(Debug, Clone)]
pub struct Detached {
    /// The executable (this program).
    pub exe: PathBuf,
    /// Its arguments.
    pub args: Vec<OsString>,
    /// Its environment; `None` keeps this process's.
    pub env: Option<Vec<(OsString, OsString)>>,
    /// Receives the daemon's output (appended).
    pub log_path: PathBuf,
    /// Where the daemon will answer.
    pub socket: PathBuf,
    /// Bounds the wait for the daemon to answer.
    pub timeout: Duration,
}

/// Puts the child outside this terminal's job control, so it outlives the terminal.
#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // A new process group: Ctrl-C and the terminal's hangup reach the foreground group,
    // not the daemon.
    cmd.process_group(0);
}

#[cfg(windows)]
fn detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    // A console of its own without a window: the CLIs it runs share it. Without any
    // console (`DETACHED_PROCESS`) Windows opens a window for each of them.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

#[cfg(not(any(unix, windows)))]
fn detach(_cmd: &mut Command) {}

/// Launches `d` as a background daemon with stdin closed and output appended to its
/// log, then waits until it answers on its socket, exits, or the timeout passes.
///
/// # Errors
///
/// When it cannot start, exits during start, or does not answer in time.
pub async fn start_detached(d: &Detached) -> Result<InitializeResult, Error> {
    if let Some(dir) = d.log_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::io("create log directory", e))?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&d.log_path)
        .map_err(|e| Error::io("open daemon log", e))?;
    // Where this start's output begins, so a failed start can say what the daemon said.
    let start_at = log.metadata().map_or(0, |m| m.len());
    let log_err = log
        .try_clone()
        .map_err(|e| Error::io("open daemon log", e))?;
    let mut cmd = Command::new(&d.exe);
    cmd.args(&d.args)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err);
    if let Some(env) = &d.env {
        cmd.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    }
    detach(&mut cmd);
    // The daemon outlives this process: std's Child does not kill on drop.
    let spawned = {
        // The daemon gets its log, not this program's pipes (#428).
        let _private = openchef_procs::console::private_std_handles();
        cmd.spawn()
    };
    let mut child = spawned.map_err(|e| Error::io("start daemon", e))?;
    let deadline = Instant::now() + d.timeout;
    loop {
        match Client::dial(&d.socket, "openchef-start").await {
            Ok(c) => {
                let info = c.daemon.clone();
                c.close();
                return Ok(info);
            }
            Err(openchef_api::Error::NotRunning) => {}
            Err(e) => return Err(Error::Api(e)),
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(Error::StartFailed(
                match said_since(&d.log_path, start_at) {
                    Some(said) => format!("exited during start ({status}): {said}"),
                    None => format!(
                        "exited during start ({status}); see {}",
                        d.log_path.display()
                    ),
                },
            ));
        }
        if Instant::now() > deadline {
            return Err(Error::StartFailed(format!(
                "not answering after {:?}; see {}",
                d.timeout,
                d.log_path.display()
            )));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The last lines the daemon wrote to `log` after `from` (its own `Error: …` report
/// when it exits during start), without that prefix; `None` when it wrote nothing.
fn said_since(log: &std::path::Path, from: u64) -> Option<String> {
    const LINES: usize = 12;
    let text = std::fs::read(log).ok()?;
    let start = usize::try_from(from).ok()?.min(text.len());
    let said = String::from_utf8_lossy(&text[start..]);
    let lines: Vec<&str> = said.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(LINES)..].join("\n");
    // `openchef` prints `error: …`; a plain Rust `main` prints `Error: …`.
    let tail = ["error: ", "Error: "]
        .iter()
        .find_map(|p| tail.strip_prefix(p))
        .unwrap_or(&tail)
        .trim()
        .to_owned();
    (!tail.is_empty()).then_some(tail)
}
