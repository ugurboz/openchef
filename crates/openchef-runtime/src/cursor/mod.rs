//! Cursor's CLI over the Agent Client Protocol (`cursor-agent agent stdio`, D-091): its
//! options and environment. The session itself is the shared ACP one
//! ([`crate::acp`]).
//!
//! The CLI starts every command as its own child, so OpenChef's sandbox covers them;
//! its own sandbox stays off (it is Seatbelt too, which cannot nest). An agent session
//! starts in Cursor's ask mode: read-only tools and commands run, every other one asks
//! OpenChef. Project MCP servers, hooks and skills wait for folder trust, which
//! OpenChef never grants and the sandbox keeps the agent from writing.
//!
//! The same command name is also Cursor CLI (builds named by date, `cursor-agent acp`,
//! D-107): another program with another protocol. It never asks before it edits, so it
//! runs only inside OpenChef's sandbox. What is its own is in [`cli`].

pub(crate) mod cli;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::acp::{AcpSession, Cli};
use crate::{Error, Launch, Runtime, SessionRef, SessionSpec, resolve_launch};

/// The runtime identifier.
pub const NAME: &str = "cursor";

/// How to run Cursor's CLI.
#[derive(Debug, Clone)]
pub struct CursorOptions {
    /// The executable (default `cursor-agent`, resolved through `PATH`).
    pub binary: PathBuf,
    /// Arguments that start Grok Build's ACP server (default `["agent", "stdio"]`).
    /// Cursor CLI's are [`CLI_ARGS`].
    pub args: Vec<String>,
    /// Reported to the CLI in `initialize`.
    pub client_version: String,
    /// D-016: how long an interrupt waits for `cancelled`.
    pub interrupt_wait: Duration,
    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub close_wait: Duration,
}

impl Default for CursorOptions {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("cursor-agent"),
            args: vec!["agent".to_owned(), "stdio".to_owned()],
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            interrupt_wait: Duration::from_secs(10),
            close_wait: Duration::from_secs(3),
        }
    }
}

/// The variables that give Cursor CLI `dir` for its settings and state instead of
/// `~/.cursor`.
#[must_use]
pub fn cli_home_env(dir: &Path) -> Vec<(String, String)> {
    ["CURSOR_CONFIG_DIR", "CURSOR_DATA_DIR"]
        .map(|k| (k.to_owned(), dir.to_string_lossy().into_owned()))
        .to_vec()
}

/// The models Cursor CLI's ACP session offers, without their parameters. Its `models`
/// command lists other ids, which the session does not take. No prompt is sent. The CLI's
/// settings and sessions stay in `dir`; it also refreshes its built-in skills in
/// `~/.cursor`, as every start of it does.
///
/// # Errors
///
/// The CLI did not shake hands, or offers no models (usually: not signed in).
pub async fn cli_models(binary: &Path, dir: &Path, wait: Duration) -> Result<Vec<String>, Error> {
    let env = std::env::vars().chain(cli_home_env(dir)).collect();
    let args = CLI_ARGS.map(str::to_owned);
    let got = crate::acp::probe(binary, &args, dir, env, wait).await?;
    let mut models: Vec<String> = Vec::new();
    for m in &got.models {
        let bare = cli::bare_model(m);
        if !models.iter().any(|x| x == bare) {
            models.push(bare.to_owned());
        }
    }
    if models.is_empty() {
        return Err(start_error(
            got.problem.unwrap_or_else(|| "it offers no models".into()),
        ));
    }
    Ok(models)
}

/// A Cursor session: the shared ACP session.
pub type CursorSession = AcpSession;

/// Cursor's CLI as a [`Runtime`].
#[derive(Debug, Clone)]
pub struct CursorRuntime {
    options: CursorOptions,
}

/// The arguments that start Cursor CLI's ACP server.
pub const CLI_ARGS: [&str; 1] = ["acp"];

/// Why Cursor CLI does not start outside the sandbox.
const CONFINED_ONLY: &str =
    "Cursor CLI does not ask before it edits, so OpenChef runs it only confined (D-107)";

/// Whether `binary` starts Cursor CLI (a build named by date) and not Grok Build.
#[must_use]
pub fn is_cursor_cli(binary: &Path) -> bool {
    resolve_launch(binary).is_ok_and(|l| launches_cursor_cli(&l))
}

/// Whether `launch` is Cursor CLI: its program, or the script its Node runs, lies beside
/// the CLI's `index.js`. Grok Build is one native executable.
#[must_use]
pub fn launches_cursor_cli(launch: &Launch) -> bool {
    let file = launch.script.as_ref().unwrap_or(&launch.program);
    std::fs::canonicalize(file)
        .ok()
        .and_then(|f| Some(f.parent()?.join("index.js").is_file()))
        .unwrap_or(false)
}

impl Default for CursorRuntime {
    fn default() -> Self {
        Self::new(CursorOptions::default())
    }
}

impl CursorRuntime {
    /// A runtime with these options.
    #[must_use]
    pub fn new(options: CursorOptions) -> Self {
        Self { options }
    }

    async fn begin(&self, spec: SessionSpec, id: Option<String>) -> Result<AcpSession, Error> {
        if spec.dir.as_os_str().is_empty() {
            return Err(start_error("the session needs a working directory"));
        }
        // Looked at for every session: the CLI may be replaced while the daemon runs.
        let cli = if is_cursor_cli(&self.options.binary) {
            if spec.confine.is_none() {
                return Err(start_error(CONFINED_ONLY));
            }
            Cli::CursorDated(self.options.clone())
        } else {
            Cli::Cursor(self.options.clone())
        };
        AcpSession::begin(Arc::new(cli), spec, id).await
    }
}

fn start_error(message: impl Into<String>) -> Error {
    Error::Start {
        runtime: NAME,
        message: message.into(),
    }
}

impl Runtime for CursorRuntime {
    type Session = AcpSession;

    fn name(&self) -> &'static str {
        NAME
    }

    /// Starts a new ACP session.
    async fn open(&self, spec: SessionSpec) -> Result<AcpSession, Error> {
        self.begin(spec, None).await
    }

    /// Loads a session in a new process (`session/load`).
    async fn resume(&self, session: SessionRef, spec: SessionSpec) -> Result<AcpSession, Error> {
        if session.runtime != NAME || session.id.is_empty() {
            return Err(start_error(format!("cannot resume {session:?}")));
        }
        self.begin(spec, Some(session.id)).await
    }
}

/// The variables the CLI starts with: no self-update in the middle of a task.
pub(crate) fn env() -> Vec<(String, String)> {
    vec![("GROK_DISABLE_AUTOUPDATER".to_owned(), "1".to_owned())]
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::Path;
    use std::sync::Arc;

    use super::{CursorOptions, CursorRuntime, NAME, env, is_cursor_cli};
    use crate::Runtime as _;

    /// An install of Cursor CLI in `dir`: the launcher beside `index.js`.
    fn install(dir: &Path) -> std::path::PathBuf {
        let launcher = dir.join("cursor-agent");
        for f in [&launcher, &dir.join("index.js")] {
            std::fs::write(f, "").unwrap();
        }
        launcher
    }

    /// D-107: the two CLIs of one name are told apart by what is installed.
    #[test]
    fn cursor_cli_is_told_from_grok_build() {
        let dir = tempfile::tempdir().unwrap();
        let grok = dir.path().join("grok");
        std::fs::write(&grok, "").unwrap();
        assert!(!is_cursor_cli(&grok), "one native executable");
        assert!(!is_cursor_cli(Path::new("/no/such/cursor-agent")));
        let build = dir.path().join("versions");
        std::fs::create_dir(&build).unwrap();
        let launcher = install(&build);
        assert!(is_cursor_cli(&launcher));
        #[cfg(unix)]
        {
            let link = dir.path().join("cursor-agent");
            std::os::unix::fs::symlink(&launcher, &link).unwrap();
            assert!(is_cursor_cli(&link), "through the link its installer makes");
        }
    }

    /// D-107: without a confinement Cursor CLI is not even started.
    #[tokio::test]
    async fn cursor_cli_refuses_a_host_session() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = CursorRuntime::new(CursorOptions {
            binary: install(dir.path()),
            ..CursorOptions::default()
        });
        let mut spec = crate::acp::replay_tests::fixture_spec(
            openchef_core::PermissionMode::AcceptEdits,
            Arc::default(),
        );
        spec.dir = dir.path().to_path_buf();
        let refused = runtime.open(spec).await.map(drop).unwrap_err().to_string();
        assert!(refused.contains("only confined (D-107)"), "{refused}");
    }

    #[test]
    fn defaults() {
        let o = CursorOptions::default();
        assert_eq!(
            (o.binary.to_str(), o.args.as_slice()),
            (
                Some("cursor-agent"),
                &["agent".to_owned(), "stdio".to_owned()][..]
            )
        );
        assert_eq!(CursorRuntime::default().name(), NAME);
        assert_eq!(
            env(),
            [("GROK_DISABLE_AUTOUPDATER".to_owned(), "1".to_owned())]
        );
    }
}
