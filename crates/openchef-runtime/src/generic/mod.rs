//! Any agent of the ACP registry (D-095): the command and arguments the registry gives
//! start its ACP server. The session is the shared ACP one ([`crate::acp`]); nothing
//! is known of the agent beyond the protocol, so no mode or settings file is set and
//! its sessions always run in OpenChef's sandbox.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::acp::{AcpSession, Cli};
use crate::winshell::WindowsShell;
use crate::{Error, Runtime, SessionRef, SessionSpec};

/// The runtime identifier errors and session references carry; the engine knows each
/// agent by its registry id.
pub const NAME: &str = "acp";

/// How to run one ACP agent.
#[derive(Debug, Clone)]
pub struct GenericOptions {
    /// The executable.
    pub binary: PathBuf,
    /// Arguments that start its ACP server.
    pub args: Vec<String>,
    /// Reported to the agent in `initialize`.
    pub client_version: String,
    /// D-016: how long an interrupt waits for `cancelled`.
    pub interrupt_wait: Duration,
    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub close_wait: Duration,
    /// The shell that runs its commands on Windows.
    pub shell: WindowsShell,
}

impl GenericOptions {
    /// Options for `binary` started with `args`.
    #[must_use]
    pub fn new(binary: PathBuf, args: Vec<String>, client_version: String) -> Self {
        Self {
            binary,
            args,
            client_version,
            interrupt_wait: Duration::from_secs(10),
            close_wait: Duration::from_secs(3),
            shell: WindowsShell::Unknown,
        }
    }
}

/// An ACP agent as a [`Runtime`].
#[derive(Debug, Clone)]
pub struct GenericRuntime {
    cli: Arc<Cli>,
}

impl GenericRuntime {
    /// A runtime with these options.
    #[must_use]
    pub fn new(options: GenericOptions) -> Self {
        Self {
            cli: Arc::new(Cli::Generic(options)),
        }
    }

    async fn begin(&self, spec: SessionSpec, id: Option<String>) -> Result<AcpSession, Error> {
        if spec.dir.as_os_str().is_empty() {
            return Err(Error::Start {
                runtime: NAME,
                message: "the session needs a working directory".into(),
            });
        }
        AcpSession::begin(Arc::clone(&self.cli), spec, id).await
    }
}

impl Runtime for GenericRuntime {
    type Session = AcpSession;

    fn name(&self) -> &'static str {
        NAME
    }

    /// Starts a new ACP session.
    async fn open(&self, spec: SessionSpec) -> Result<AcpSession, Error> {
        self.begin(spec, None).await
    }

    /// Loads a session in a new process (`session/load`). `session` carries the registry
    /// id the engine knows the agent by, which this runtime does not know.
    async fn resume(&self, session: SessionRef, spec: SessionSpec) -> Result<AcpSession, Error> {
        if session.id.is_empty() {
            return Err(Error::Start {
                runtime: NAME,
                message: format!("cannot resume {session:?}"),
            });
        }
        self.begin(spec, Some(session.id)).await
    }
}

#[cfg(test)]
mod tests {
    use super::{GenericOptions, GenericRuntime, NAME};
    use crate::Runtime as _;

    #[test]
    fn options_keep_the_registry_command() {
        let o = GenericOptions::new("/bin/qwen".into(), vec!["--acp".into()], "1".into());
        assert_eq!(
            (o.binary.to_str(), o.args.as_slice()),
            (Some("/bin/qwen"), &["--acp".to_owned()][..])
        );
        assert_eq!(GenericRuntime::new(o).name(), NAME);
    }
}
