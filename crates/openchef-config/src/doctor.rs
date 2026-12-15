//! Runtime detection for `openchef doctor` and `openchef init`: which agent CLIs are
//! installed, their versions and whether they are logged in. Only read-only status
//! commands are run.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;

use openchef_runtime::{ProgramProblem, resolve_program};

use crate::Runtime;

openchef_core::string_enum! {
    /// Whether a CLI reports a login.
    pub enum Login: "login state" {
        /// Logged in.
        LoggedIn => "logged_in",
        /// Not logged in.
        LoggedOut => "logged_out",
        /// The CLI cannot tell (or its answer was not understood).
        Unknown => "unknown",
    }
}

/// What doctor found for one agent CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuntimeStatus {
    /// The runtime.
    pub runtime: Runtime,
    /// The executable name looked up on `PATH`.
    pub binary: &'static str,
    /// Whether it was found.
    pub found: bool,
    /// The executable that will be started: on Windows the native executable behind
    /// an npm script shim, never the shim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The version it reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Login state.
    pub login: Login,
    /// The CLI's own words about the login, or how to log in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_detail: Option<String>,
    /// Why it cannot be used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

impl RuntimeStatus {
    /// Whether OpenChef can drive this runtime. An unknown login does not block it.
    #[must_use]
    pub fn usable(&self) -> bool {
        self.found && self.problem.is_none() && self.login != Login::LoggedOut
    }
}

/// The result of one command. A non-zero exit is a result, not an error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// Standard output.
    pub stdout: Vec<u8>,
    /// Standard error.
    pub stderr: Vec<u8>,
    /// Exit code (−1 when killed by a signal).
    pub code: i32,
}

/// Runs a status command. Errors are failures to run it at all (missing binary,
/// timeout).
pub trait Runner: Send + Sync {
    /// Runs `program` with `args`, giving up after `timeout`.
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> Result<CommandOutput, String>;
}

/// Resolves an agent CLI to the executable that will be started.
type LookPath = Box<dyn Fn(&str) -> Result<PathBuf, ProgramProblem> + Send + Sync>;

/// Finds and inspects agent CLIs.
pub struct Detector {
    look_path: LookPath,
    runner: Box<dyn Runner>,
    timeout: Duration,
}

impl std::fmt::Debug for Detector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Detector")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Detector {
    /// A detector for the real `PATH` and processes. It resolves each CLI the way the
    /// adapters do ([`resolve_program`]), so doctor reports what will be started.
    #[must_use]
    pub fn system() -> Self {
        Self::with_resolver(
            |binary| resolve_program(Path::new(binary)),
            SystemRunner,
            Duration::from_secs(15),
        )
    }

    /// A detector with explicit lookup and runner (tests); `None` means not installed.
    pub fn new(
        look_path: impl Fn(&str) -> Option<PathBuf> + Send + Sync + 'static,
        runner: impl Runner + 'static,
        timeout: Duration,
    ) -> Self {
        Self::with_resolver(
            move |binary| look_path(binary).ok_or(ProgramProblem::NotFound),
            runner,
            timeout,
        )
    }

    /// A detector with an explicit resolver and runner (tests).
    pub fn with_resolver(
        resolve: impl Fn(&str) -> Result<PathBuf, ProgramProblem> + Send + Sync + 'static,
        runner: impl Runner + 'static,
        timeout: Duration,
    ) -> Self {
        Self {
            look_path: Box::new(resolve),
            runner: Box::new(runner),
            timeout,
        }
    }

    /// The agents of the ACP registry (D-095) installed here, found the way the native
    /// runtimes are. Nothing is run.
    #[must_use]
    pub fn acp_agents(
        &self,
        registry: &[crate::acp_registry::Agent],
    ) -> Vec<crate::acp_registry::Found> {
        let home = std::env::home_dir().unwrap_or_default();
        let mut found = crate::acp_registry::discover(registry, |c| match (self.look_path)(c) {
            Ok(path) => Some(path),
            // An npm shim may run a JavaScript agent with Node (#510); starting it says
            // whether it can, or why not.
            Err(ProgramProblem::ScriptShim { shim }) => Some(shim),
            Err(ProgramProblem::NotFound) => None,
        });
        for f in &mut found {
            f.agent
                .args
                .extend(crate::acp_registry::login_args(&f.agent.id, &home));
        }
        found
    }

    /// Inspects every supported runtime. It never fails as a whole; problems are
    /// reported per runtime.
    #[must_use]
    pub fn detect(&self) -> Vec<RuntimeStatus> {
        Runtime::NATIVE.iter().map(|&rt| self.inspect(rt)).collect()
    }

    fn inspect(&self, runtime: Runtime) -> RuntimeStatus {
        let binary = runtime.binary();
        let mut st = RuntimeStatus {
            runtime,
            binary,
            found: false,
            path: None,
            version: None,
            login: Login::Unknown,
            login_detail: None,
            problem: None,
        };
        let path = match (self.look_path)(binary) {
            Ok(path) => path,
            Err(problem) => {
                // A script shim is installed but cannot be started: found, unusable.
                st.found = match &problem {
                    ProgramProblem::NotFound => false,
                    ProgramProblem::ScriptShim { shim } => {
                        st.version = shim_build(runtime, shim);
                        true
                    }
                };
                st.problem = st
                    .version
                    .as_deref()
                    .and_then(|v| unsupported(runtime, v))
                    .or_else(|| Some(problem.to_string()));
                return st;
            }
        };
        st.found = true;
        match self.runner.run(&path, &["--version"], self.timeout) {
            Err(e) => st.problem = Some(format!("version check failed: {e}")),
            Ok(out) if out.code != 0 => {
                st.problem = Some(format!("version check exited with code {}", out.code));
            }
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stdout);
                st.version = match runtime {
                    Runtime::Codex => text.split_whitespace().last(),
                    Runtime::Claude | Runtime::Agy => text.split_whitespace().next(),
                    // "grok 2.0.15 (f5c6f2a85b5a, public 1.0.106) [unified]"; Cursor CLI
                    // prints only its version ("2026.12.10-bbb5732", #482).
                    Runtime::Cursor => text
                        .split_whitespace()
                        .find(|w| w.starts_with(|c: char| c.is_ascii_digit())),
                    // "opencode v2.5.1"
                    Runtime::OpenCode => text
                        .split_whitespace()
                        .last()
                        .map(|v| v.trim_start_matches('v')),
                    // Found through the registry, never inspected here (D-095).
                    Runtime::Acp => None,
                }
                .map(str::to_owned);
                st.problem = st.version.as_deref().and_then(|v| unsupported(runtime, v));
                // A build OpenChef has not measured is never asked anything more: its
                // commands may mean something else (Cursor CLI reads `usage` as a prompt).
                if st.problem.is_none() {
                    let (login, detail) = self.login(runtime, &path);
                    st.login = login;
                    st.login_detail = detail;
                }
            }
        }
        st.path = Some(path);
        st
    }

    fn login(&self, runtime: Runtime, path: &Path) -> (Login, Option<String>) {
        match runtime {
            Runtime::Claude => match self.runner.run(path, &["auth", "status"], self.timeout) {
                Err(e) => (Login::Unknown, Some(format!("claude auth status: {e}"))),
                Ok(out) => claude_login(&out),
            },
            Runtime::Codex => match self.runner.run(path, &["login", "status"], self.timeout) {
                Err(e) => (Login::Unknown, Some(format!("codex login status: {e}"))),
                Ok(out) if out.code != 0 => {
                    (Login::LoggedOut, Some("run `codex login`".to_owned()))
                }
                Ok(out) => {
                    // codex prints its status ("Logged in using ChatGPT") on stderr.
                    let text = String::from_utf8_lossy(
                        if out.stdout.iter().all(u8::is_ascii_whitespace) {
                            &out.stderr
                        } else {
                            &out.stdout
                        },
                    )
                    .trim()
                    .to_owned();
                    (Login::LoggedIn, Some(text).filter(|t| !t.is_empty()))
                }
            },
            // agy exposes no login status command (checked on agy 1.5.16); report it as
            // unknown rather than guess.
            Runtime::Agy => (
                Login::Unknown,
                Some("agy has no login status command".to_owned()),
            ),
            Runtime::Cursor => match self.runner.run(path, &["usage"], self.timeout) {
                Err(e) => (Login::Unknown, Some(format!("cursor-agent usage: {e}"))),
                Ok(out) => cursor_login(&out),
            },
            // OpenCode's own free models need no login; the providers it is signed in
            // to are listed by `opencode auth list`.
            Runtime::Acp => (Login::Unknown, None),
            Runtime::OpenCode => match self.runner.run(path, &["auth", "list"], self.timeout) {
                Err(e) => (Login::Unknown, Some(format!("opencode auth list: {e}"))),
                Ok(out) => opencode_login(&out),
            },
        }
    }
}

/// The build behind Cursor CLI's Windows shim: it installs `cursor-agent.cmd` beside a
/// `versions\<build>` folder (`node.exe` and `index.js`, #507), newest build last.
fn shim_build(runtime: Runtime, shim: &Path) -> Option<String> {
    match runtime {
        Runtime::Cursor => std::fs::read_dir(shim.parent()?.join("versions"))
            .ok()?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with(|c: char| c.is_ascii_digit()))
            .max(),
        Runtime::Claude | Runtime::Codex | Runtime::Agy | Runtime::OpenCode | Runtime::Acp => None,
    }
}

/// Why OpenChef cannot drive `runtime` at `version` yet: a build whose protocol it has
/// not measured. Cursor's CLI changed every command OpenChef uses with its date-named
/// builds (#482); OpenCode before 2.x sends permission requests without the tool's
/// name, so Chef's own tools would ask the user (#479).
fn unsupported(runtime: Runtime, version: &str) -> Option<String> {
    let major = version
        .split(['.', '-'])
        .next()
        .and_then(|m| m.parse::<u32>().ok())?;
    match runtime {
        Runtime::Cursor if major >= 2000 => Some(format!(
            "Cursor CLI {version} is not supported yet: OpenChef drives Grok Build 2.x as `cursor` (#482)"
        )),
        Runtime::OpenCode if major < 2 => Some(format!(
            "OpenCode {version} is too old: install 2.x from github.com/anomalyco/opencode/releases (npm's opencode-ai is 1.x, #479)"
        )),
        Runtime::Claude
        | Runtime::Codex
        | Runtime::Agy
        | Runtime::Cursor
        | Runtime::OpenCode
        | Runtime::Acp => None,
    }
}

/// `cursor-agent usage` prints the account's plan ("Plan: Free") only when signed in.
fn cursor_login(out: &CommandOutput) -> (Login, Option<String>) {
    let text = String::from_utf8_lossy(&out.stdout);
    match text.lines().find_map(|l| l.trim().strip_prefix("Plan:")) {
        Some(plan) if out.code == 0 => (Login::LoggedIn, Some(format!("{} plan", plan.trim()))),
        Some(_) | None => (
            Login::LoggedOut,
            Some("run `cursor-agent login`".to_owned()),
        ),
    }
}

/// `opencode auth list` prints one line per stored credential ("Gemini API key  …
/// stored"); none still leaves OpenCode's own free models.
fn opencode_login(out: &CommandOutput) -> (Login, Option<String>) {
    let text = String::from_utf8_lossy(&out.stdout);
    let stored = text
        .lines()
        .filter(|l| l.trim_end().ends_with("stored"))
        .count();
    match stored {
        0 => (
            Login::LoggedIn,
            Some("no providers; OpenCode's free models only".to_owned()),
        ),
        1 => (Login::LoggedIn, Some("1 provider".to_owned())),
        n => (Login::LoggedIn, Some(format!("{n} providers"))),
    }
}

fn claude_login(out: &CommandOutput) -> (Login, Option<String>) {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Status {
        logged_in: Option<bool>,
        #[serde(default)]
        auth_method: String,
    }
    match serde_json::from_slice::<Status>(&out.stdout)
        .ok()
        .and_then(|s| s.logged_in.map(|l| (l, s.auth_method)))
    {
        Some((true, method)) => (Login::LoggedIn, Some(method).filter(|m| !m.is_empty())),
        Some((false, _)) => (Login::LoggedOut, Some("run `claude auth login`".to_owned())),
        None => (
            Login::Unknown,
            Some(format!(
                "claude auth status: unexpected output (exit {})",
                out.code
            )),
        ),
    }
}

/// Runs commands as real child processes.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> Result<CommandOutput, String> {
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("run {}: {e}", program.display()))?;
        // Drain both pipes on their own threads so a chatty command cannot block on a
        // full pipe while we wait for it.
        let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut pipe) = pipe {
                    // A read error leaves what was read so far, which is all we can report.
                    drop(pipe.read_to_end(&mut buf));
                }
                buf
            })
        };
        let stdout = drain(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let stderr = drain(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        );
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    // The command is abandoned; failing to kill or reap it changes nothing.
                    drop(child.kill());
                    drop(child.wait());
                    return Err(format!("timed out after {}s", timeout.as_secs()));
                }
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(e) => return Err(format!("wait for {}: {e}", program.display())),
            }
        };
        Ok(CommandOutput {
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
            code: status.code().unwrap_or(-1),
        })
    }
}
