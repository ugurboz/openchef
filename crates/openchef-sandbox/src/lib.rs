//! OpenChef's built-in OS sandbox (`docs/architecture.md` §21.3, D-028, D-032, D-036,
//! D-051): one policy intent, enforced by the operating system's own primitives.
//!
//! - **macOS:** a Seatbelt profile generated per session and applied with
//!   `sandbox-exec`. Paths reach the profile as `-D` parameters, never inside the
//!   profile text, so no path can change the profile's meaning.
//! - **Linux:** the hidden helper `openchef __sandbox` confines itself with Landlock and
//!   a seccomp deny list, then `exec`s the command ([`run_helper`]).
//! - **Windows:** the same hidden helper opens the policy's paths to an `AppContainer`
//!   with ACEs and starts the command inside it, in the task's Job Object (S3).
//!
//! The sandbox wraps a process's [`Spec`] before it starts; `openchef-procs` still owns
//! the process tree. It confines files; the network stays open in v1.
//!
//! This crate talks to the operating system directly, so `unsafe` is allowed here
//! (D-030). Every `unsafe` block must carry a `// SAFETY:` comment.
#![allow(unsafe_code)]

#[cfg(windows)]
mod appcontainer;
#[cfg(windows)]
mod cmdline;
mod env;
#[cfg(any(target_os = "linux", windows))]
mod helper;
#[cfg(target_os = "linux")]
mod linux;
mod owner;
mod policy;
#[cfg(any(target_os = "macos", test))]
mod seatbelt;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub use env::{CACHE_VARS, sandbox_env};
use openchef_procs::Spec;
pub use owner::{restrict_dir_to_owner, restrict_to_owner};
pub use policy::{AgentCli, AgentState, Policy, agent_env, agent_state};

/// The hidden subcommand of the `openchef` binary that confines a command: on Linux it
/// confines itself and execs; on Windows it starts the command in an `AppContainer`.
pub const HELPER_COMMAND: &str = "__sandbox";

/// Why a process cannot be confined.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// This platform has no sandbox yet.
    #[error("sandbox: not available on this platform yet")]
    Unsupported,
    /// The platform's sandbox is missing or does not apply.
    #[error("sandbox: {0}")]
    Unavailable(String),
    /// The policy is unusable (a relative or unresolvable path).
    #[error("sandbox: policy: {0}")]
    Policy(String),
    /// The helper was called wrongly.
    #[error("sandbox: helper: {0}")]
    Helper(String),
}

/// Rewrites `spec` so that the process starts confined by `policy`. `helper` is the
/// `openchef` executable (Linux and Windows run `helper __sandbox …`).
///
/// # Errors
///
/// [`Error::Unsupported`] on platforms without a sandbox; [`Error::Policy`] for a bad
/// policy; [`Error::Unavailable`] when the platform cannot enforce it (Windows: a
/// volume without ACLs, a home directory open to every `AppContainer`). It never returns
/// an unconfined spec.
pub fn wrap(policy: &Policy, spec: Spec, helper: &Path) -> Result<Spec, Error> {
    platform_wrap(&policy.canonical()?, spec, helper)
}

/// The run of `helper` that opens `policy`'s paths before a confined process starts, or
/// `None` when nothing is left to open. Only Windows needs it: an ACE is written to every
/// file below a path, which can take longer than an agent CLI may take to start (#717).
/// Whoever waits for the run may kill it; the next one starts over.
///
/// # Errors
///
/// As [`wrap`].
pub fn prepare(policy: &Policy, helper: &Path) -> Result<Option<Spec>, Error> {
    #[cfg(windows)]
    {
        appcontainer::prepare(&policy.canonical()?, helper)
    }
    #[cfg(not(windows))]
    {
        // Nothing on disk changes for a session on macOS and Linux.
        let _unused = (policy, helper);
        Ok(None)
    }
}

/// macOS needs no helper: `sandbox-exec` applies the profile.
#[cfg(target_os = "macos")]
#[allow(clippy::unnecessary_wraps)] // the same signature on every platform
fn platform_wrap(policy: &Policy, spec: Spec, _helper: &Path) -> Result<Spec, Error> {
    Ok(seatbelt::wrap(policy, spec))
}

#[cfg(target_os = "linux")]
fn platform_wrap(policy: &Policy, spec: Spec, helper: &Path) -> Result<Spec, Error> {
    helper::spec(policy, spec, helper)
}

/// Windows refuses up front what it cannot run confined (a batch file) or what ACLs
/// cannot confine, then runs the helper. The helper's `PATH` is the spec's.
#[cfg(windows)]
fn platform_wrap(policy: &Policy, spec: Spec, helper: &Path) -> Result<Spec, Error> {
    let path = spec
        .env
        .iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| v.as_os_str());
    cmdline::check_program(&spec.program, path, spec.dir.as_deref())?;
    appcontainer::preflight(policy)?;
    helper::spec(policy, spec, helper)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn platform_wrap(_policy: &Policy, _spec: Spec, _helper: &Path) -> Result<Spec, Error> {
    Err(Error::Unsupported)
}

/// What the platform's sandbox can enforce, for `openchef doctor` and fail-closed
/// checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Support {
    /// The mechanism (`seatbelt`, `landlock`, `appcontainer`).
    pub mechanism: &'static str,
    /// Details for people (`Landlock ABI 4, partially enforced`).
    pub detail: String,
}

/// Checks that the sandbox applies here by confining a trivial command.
///
/// # Errors
///
/// [`Error::Unsupported`] or [`Error::Unavailable`] with the reason.
pub fn check() -> Result<Support, Error> {
    #[cfg(target_os = "macos")]
    {
        seatbelt::check()
    }
    #[cfg(target_os = "linux")]
    {
        linux::check()
    }
    #[cfg(windows)]
    {
        appcontainer::check()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        Err(Error::Unsupported)
    }
}

/// Whether an agent CLI can run confined here. On Windows agy cannot: it keeps its
/// login in Credential Manager, which an `AppContainer` cannot reach (S3 D.12), so its
/// sessions are refused rather than started logged out.
///
/// # Errors
///
/// [`Error::Unavailable`] with the reason.
pub fn runtime_support(cli: AgentCli) -> Result<(), Error> {
    match cli {
        AgentCli::Agy if cfg!(windows) => Err(Error::Unavailable(
            "agy keeps its login in Windows Credential Manager, which a sandboxed process \
             cannot reach, so agy cannot work in the sandbox here: its tasks in sandbox mode \
             or while you are away fail"
                .into(),
        )),
        AgentCli::Agy
        | AgentCli::Claude
        | AgentCli::Codex
        | AgentCli::OpenCode
        | AgentCli::Cursor
        | AgentCli::CursorDated => Ok(()),
    }
}

/// Removes what the sandbox left on disk for `policy`: on Windows the ACEs that open
/// its paths, which are kept between runs because propagating them is slow; nothing on
/// macOS and Linux.
///
/// # Errors
///
/// [`Error::Policy`] for a bad policy; [`Error::Unavailable`] when an ACL cannot be
/// changed.
pub fn release(policy: &Policy) -> Result<(), Error> {
    let policy = policy.canonical()?;
    #[cfg(windows)]
    {
        appcontainer::release(&policy)
    }
    #[cfg(not(windows))]
    {
        // Nothing persists outside Windows.
        drop(policy);
        Ok(())
    }
}

/// The helper's whole job (`openchef __sandbox --policy <json> -- CMD…`): on Linux it
/// confines this process, then execs the command; on Windows it starts the command in
/// the `AppContainer` and exits with the command's exit code. Returns only on failure.
///
/// # Errors
///
/// [`Error::Helper`] for bad arguments, [`Error::Unavailable`] when confinement fails,
/// in which case nothing runs.
#[cfg(target_os = "linux")]
pub fn run_helper(args: &[OsString]) -> Result<std::convert::Infallible, Error> {
    linux::run_helper(args)
}

/// The helper's whole job (`openchef __sandbox --policy <json> -- CMD…`): on Linux it
/// confines this process, then execs the command; on Windows it starts the command in
/// the `AppContainer` and exits with the command's exit code. Returns only on failure.
///
/// # Errors
///
/// [`Error::Helper`] for bad arguments, [`Error::Unavailable`] when confinement fails,
/// in which case nothing runs.
#[cfg(windows)]
pub fn run_helper(args: &[OsString]) -> Result<std::convert::Infallible, Error> {
    appcontainer::run_helper(args)
}

/// The helper exists only on Linux and Windows.
///
/// # Errors
///
/// Always [`Error::Unsupported`].
#[cfg(not(any(target_os = "linux", windows)))]
pub fn run_helper(_args: &[OsString]) -> Result<std::convert::Infallible, Error> {
    Err(Error::Unsupported)
}

/// The per-session temp dir and its parent, created owner-only.
///
/// # Errors
///
/// [`Error::Policy`] when the directory cannot be created.
pub fn private_dir(path: &Path) -> Result<PathBuf, Error> {
    std::fs::create_dir_all(path)
        .map_err(|e| Error::Policy(format!("create {}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| Error::Policy(format!("restrict {}: {e}", path.display())))?;
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{AgentCli, runtime_support};

    #[test]
    fn agy_is_refused_only_on_windows() {
        assert!(runtime_support(AgentCli::Claude).is_ok());
        assert!(runtime_support(AgentCli::Codex).is_ok());
        assert_eq!(runtime_support(AgentCli::Agy).is_err(), cfg!(windows));
    }
}
