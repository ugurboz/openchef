//! Runtime detection for `openchef doctor` and `openchef init`: which agent CLIs are
//! installed, their versions and whether they are logged in. Only read-only status
//! commands are run.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use openchef_runtime::{Launch, ProgramProblem, cursor, resolve_launch, resolve_program};

use crate::{PlanTier, Runtime};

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

/// What doctor found for one agent CLI; also what the daemon's `clis/check` answers
/// (#575).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeStatus {
    /// The runtime.
    pub runtime: Runtime,
    /// The executable name looked up on `PATH`.
    pub binary: Cow<'static, str>,
    /// Whether it was found.
    pub found: bool,
    /// The executable that will be started: on Windows the native executable behind
    /// an npm script shim, never the shim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    /// The version it reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Login state.
    pub login: Login,
    /// The CLI's own words about the login, or how to log in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_detail: Option<String>,
    /// Why it cannot be used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// It decides its own edits, so it runs only confined and is never Chef (Cursor CLI,
    /// D-107).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confined_only: bool,
}

impl RuntimeStatus {
    /// Whether OpenChef can drive this runtime. An unknown login does not block it.
    #[must_use]
    pub fn usable(&self) -> bool {
        self.found && self.problem.is_none() && self.login != Login::LoggedOut
    }

    /// The plan the CLI itself named, when OpenChef knows it (#575): only Cursor names
    /// one ("Free plan"); every other plan is the user's to give.
    #[must_use]
    pub fn plan_tier(&self) -> Option<PlanTier> {
        if self.runtime != Runtime::Cursor || self.login != Login::LoggedIn {
            return None;
        }
        let named = self.login_detail.as_deref()?.strip_suffix(" plan")?;
        match named.to_lowercase().as_str() {
            "business" | "teams" => Some(PlanTier::Team),
            other => other.parse().ok(),
        }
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

    /// Inspects every supported runtime, all at once: a slow CLI costs its own time only.
    /// It never fails as a whole; problems are reported per runtime.
    #[must_use]
    pub fn detect(&self) -> Vec<RuntimeStatus> {
        thread::scope(|s| {
            let checks: Vec<_> = Runtime::NATIVE
                .iter()
                .map(|&rt| s.spawn(move || self.inspect(rt)))
                .collect();
            checks
                .into_iter()
                .map(|c| {
                    c.join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        })
    }

    fn inspect(&self, runtime: Runtime) -> RuntimeStatus {
        let binary = runtime.binary();
        let mut st = RuntimeStatus {
            runtime,
            binary: binary.into(),
            found: false,
            path: None,
            version: None,
            login: Login::Unknown,
            login_detail: None,
            problem: None,
            confined_only: false,
        };
        let found = (self.look_path)(binary).map(|program| Launch {
            program,
            script: None,
        });
        let found = match found {
            // Cursor CLI installs only a shim on Windows; its Node starts it (#482).
            Err(ProgramProblem::ScriptShim { shim }) if runtime == Runtime::Cursor => {
                resolve_launch(&shim)
            }
            found => found,
        };
        let cli = match found {
            Ok(cli) => cli,
            Err(problem) => {
                // A script shim is installed but cannot be started: found, unusable.
                st.found = matches!(problem, ProgramProblem::ScriptShim { .. });
                st.problem = Some(problem.to_string());
                return st;
            }
        };
        st.found = true;
        match self.run(&cli, &["--version"]) {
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
                st.confined_only = runtime == Runtime::Cursor && cursor::launches_cursor_cli(&cli);
                st.problem = st
                    .version
                    .as_deref()
                    .and_then(|v| unsupported(runtime, v, st.confined_only));
                // A build OpenChef has not measured is never asked anything more: its
                // commands may mean something else (Cursor CLI reads `usage` as a prompt).
                if st.problem.is_none() {
                    let (login, detail) = self.login(runtime, &cli, st.confined_only);
                    st.login = login;
                    st.login_detail = detail;
                }
            }
        }
        st.path = Some(cli.program);
        st
    }

    /// Runs `cli` with `args`, after the script its Node runs when it has one.
    fn run(&self, cli: &Launch, args: &[&str]) -> Result<CommandOutput, String> {
        let script = cli.script.as_ref().map(|s| s.to_string_lossy());
        let args: Vec<&str> = script
            .as_deref()
            .into_iter()
            .chain(args.iter().copied())
            .collect();
        self.runner.run(&cli.program, &args, self.timeout)
    }

    fn login(&self, runtime: Runtime, cli: &Launch, cursor_cli: bool) -> (Login, Option<String>) {
        match runtime {
            Runtime::Cursor if cursor_cli => self.cursor_cli_login(cli),
            Runtime::Claude => match self.run(cli, &["auth", "status"]) {
                Err(e) => (Login::Unknown, Some(format!("claude auth status: {e}"))),
                Ok(out) => claude_login(&out),
            },
            Runtime::Codex => match self.run(cli, &["login", "status"]) {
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
            Runtime::Cursor => match self.run(cli, &["usage"]) {
                Err(e) => (Login::Unknown, Some(format!("cursor-agent usage: {e}"))),
                Ok(out) => cursor_login(&out),
            },
            // OpenCode's own free models need no login; the providers it is signed in
            // to are listed by `opencode auth list`.
            Runtime::Acp => (Login::Unknown, None),
            Runtime::OpenCode => match self.run(cli, &["auth", "list"]) {
                Err(e) => (Login::Unknown, Some(format!("opencode auth list: {e}"))),
                Ok(out) => opencode_login(&out),
            },
        }
    }
}

/// Why OpenChef cannot drive `runtime` at `version` yet: a build whose protocol it has
/// not measured. Cursor CLI's builds are named by date and recognised by their files, the
/// way its sessions recognise them (D-107), so a date build without them would be started
/// as Grok Build; OpenCode before 2.x sends permission requests without the tool's
/// name, so Chef's own tools would ask the user (#479).
fn unsupported(runtime: Runtime, version: &str, cursor_cli: bool) -> Option<String> {
    let major = version
        .split(['.', '-'])
        .next()
        .and_then(|m| m.parse::<u32>().ok())?;
    match runtime {
        Runtime::Cursor if major >= 2000 && !cursor_cli => Some(format!(
            "Cursor CLI {version} has no index.js beside it, so OpenChef does not know how to start it; install it from cursor.com (D-107)"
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

/// The plan Cursor CLI's `about` names ("Subscription Tier   Free").
fn cursor_plan(about: &CommandOutput) -> Option<String> {
    String::from_utf8_lossy(&about.stdout)
        .lines()
        .find_map(|l| l.trim().strip_prefix("Subscription Tier"))
        .map(str::trim)
        .filter(|tier| !tier.is_empty())
        .map(|tier| format!("{tier} plan"))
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

impl Detector {
    /// Cursor CLI's login: `status` says whether it is signed in (with the account's
    /// address, which is not repeated) and `about` names the plan. Never `usage`, which
    /// this CLI reads as a prompt.
    fn cursor_cli_login(&self, cli: &Launch) -> (Login, Option<String>) {
        match self.run(cli, &["status"]) {
            Err(e) => (Login::Unknown, Some(format!("cursor-agent status: {e}"))),
            Ok(out) if String::from_utf8_lossy(&out.stdout).contains("Logged in") => {
                let about = self.run(cli, &["about"]).ok();
                (Login::LoggedIn, about.as_ref().and_then(cursor_plan))
            }
            Ok(_) => (
                Login::LoggedOut,
                Some("run `cursor-agent login`".to_owned()),
            ),
        }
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
        // full pipe while we wait for it. What is read is kept as it comes, so a child
        // the command left holding a pipe open (#646) cannot keep it from us.
        let drain = |pipe: Option<Box<dyn std::io::Read + Send>>| {
            let got = Arc::new(Mutex::new(Vec::new()));
            let (done, ended) = std::sync::mpsc::channel::<()>();
            let keep = Arc::clone(&got);
            drop(thread::spawn(move || {
                let mut chunk = [0_u8; 8192];
                if let Some(mut pipe) = pipe {
                    // A read error ends the pipe; what was read so far is all we report.
                    while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                        keep.lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .extend_from_slice(&chunk[..n]);
                    }
                }
                done.send(()).ok();
            }));
            (got, ended)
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
        // The pipes end soon after the command; one a leftover child holds stays open,
        // so it gets two seconds and then what it gave is taken (#646).
        let end = Instant::now() + Duration::from_secs(2);
        let take = |(got, ended): (Arc<Mutex<Vec<u8>>>, std::sync::mpsc::Receiver<()>)| {
            ended
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .ok();
            std::mem::take(&mut *got.lock().unwrap_or_else(PoisonError::into_inner))
        };
        Ok(CommandOutput {
            stdout: take(stdout),
            stderr: take(stderr),
            code: status.code().unwrap_or(-1),
        })
    }
}
