//! The Antigravity CLI over the Agent Client Protocol (`agy acp`), per
//! `docs/architecture.md` §6.4 and D-015…D-017: its options, launch arguments and
//! settings. The session itself is the shared ACP one ([`crate::acp`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use crate::acp::{AcpSession, Cli};
use crate::{Error, Runtime, SessionRef, SessionSpec};

/// An agy session: the shared ACP session.
pub type AgySession = AcpSession;

/// The runtime identifier.
pub const NAME: &str = "agy";

/// How to run agy.
#[derive(Debug, Clone)]
pub struct AgyOptions {
    /// The executable (default `agy`, resolved through `PATH`).
    pub binary: PathBuf,
    /// Arguments that start the ACP server, before OpenChef's flags (default `["acp"]`).
    pub args: Vec<String>,
    /// agy's `--cli_dir_name` (default `openchef`): OpenChef's own settings and logs,
    /// apart from the user's agy configuration.
    pub cli_dir_name: String,
    /// Where `settings.json` is written (default
    /// `<HOME>/.gemini/antigravity-cli/<cli_dir_name>`, `HOME` from the spec's env).
    pub settings_dir: Option<PathBuf>,
    /// Permits workspaces under the temp tree, where agy's sandbox does not contain
    /// writes (D-015). Only tests set it.
    pub allow_temp_dir: bool,
    /// Reported to agy in `initialize`.
    pub client_version: String,
    /// D-016: how long an interrupt waits for `cancelled`.
    pub interrupt_wait: Duration,
    /// How long close waits for an in-flight turn (as for Claude, D-010).
    pub close_wait: Duration,
}

impl Default for AgyOptions {
    fn default() -> Self {
        Self {
            binary: PathBuf::from("agy"),
            args: vec!["acp".to_owned()],
            cli_dir_name: "openchef".to_owned(),
            settings_dir: None,
            allow_temp_dir: false,
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
            interrupt_wait: Duration::from_secs(10),
            close_wait: Duration::from_secs(3),
        }
    }
}

/// agy as a [`Runtime`].
#[derive(Debug, Clone)]
pub struct AgyRuntime {
    options: AgyOptions,
    cli: Arc<Cli>,
}

impl Default for AgyRuntime {
    fn default() -> Self {
        Self::new(AgyOptions::default())
    }
}

impl AgyRuntime {
    /// A runtime with these options.
    #[must_use]
    pub fn new(options: AgyOptions) -> Self {
        Self {
            cli: Arc::new(Cli::Agy(options.clone())),
            options,
        }
    }

    async fn begin(&self, spec: SessionSpec, id: Option<String>) -> Result<AgySession, Error> {
        if spec.dir.as_os_str().is_empty() {
            return Err(start_error("the session needs a working directory"));
        }
        let options = &self.options;
        if !options.allow_temp_dir {
            refuse_temp_dir(&spec.dir)?;
        }
        let confined = spec.confine.is_some();
        write_settings(&settings_dir(options, &spec.env, confined)?, confined)?;
        AcpSession::begin(Arc::clone(&self.cli), spec, id).await
    }
}

fn start_error(message: impl Into<String>) -> Error {
    Error::Start {
        runtime: NAME,
        message: message.into(),
    }
}

impl Runtime for AgyRuntime {
    type Session = AgySession;

    fn name(&self) -> &'static str {
        NAME
    }

    /// Starts a new ACP session.
    async fn open(&self, spec: SessionSpec) -> Result<AgySession, Error> {
        self.begin(spec, None).await
    }

    /// Loads a session in a new process (`session/load`).
    async fn resume(&self, session: SessionRef, spec: SessionSpec) -> Result<AgySession, Error> {
        if session.runtime != NAME || session.id.is_empty() {
            return Err(start_error(format!("cannot resume {session:?}")));
        }
        self.begin(spec, Some(session.id)).await
    }
}

/// The arguments that start `agy acp` for a session. agy's sandbox cannot run inside
/// OpenChef's (D-032); there OpenChef's is the sandbox and every command asks OpenChef
/// instead (`write_settings`).
pub(crate) fn args(options: &AgyOptions, confined: bool) -> Vec<String> {
    let mut args = options.args.clone();
    if !confined {
        args.push("--sandbox".to_owned());
    }
    args.extend(
        [
            "--disable-telemetry",
            "--include-default-customizations=false",
            "--cli_dir_name",
        ]
        .map(str::to_owned),
    );
    args.push(cli_dir_name(options, confined));
    args
}

/// Whether a turn's whole answer is agy's account check (`⚠ Verification Required`):
/// agy ends such a turn normally, but the Google account must be verified in the
/// browser before any prompt runs (`agy -p` prints "Eligibility check failed").
pub(crate) fn account_problem(answer: &str) -> Option<String> {
    answer
        .trim()
        .trim_start_matches('⚠')
        .trim()
        .eq_ignore_ascii_case("verification required")
        .then(|| {
            "agy: the Google account needs verification; run `agy` once and finish the check in the browser"
                .to_owned()
        })
}

/// Whether a turn's whole answer is agy's note that it could not start a model (seen
/// live: a session opened without a model list) or that its service refused the request
/// (`NOT_FOUND (code 404): …`). agy ends such a turn normally, and the session's next
/// prompts mostly end so too; a new session works.
pub(crate) fn session_problem(answer: &str) -> Option<String> {
    let note = answer.trim().strip_prefix('⚠')?.trim();
    let refused = note.split_once(" (code ").is_some_and(|(name, rest)| {
        let code = rest.split_once("): ").map_or("", |(code, _)| code);
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
            && code.parse::<u16>().is_ok()
    });
    ((refused || note.starts_with("failed to construct executor")) && !note.contains('\n'))
        .then(|| format!("agy: {note}"))
}

/// agy's `--cli_dir_name` for a session. A confined session gets a directory of its
/// own: its settings differ, and agy reads them from there.
fn cli_dir_name(options: &AgyOptions, confined: bool) -> String {
    if confined {
        format!("{}{CONFINED_SUFFIX}", options.cli_dir_name)
    } else {
        options.cli_dir_name.clone()
    }
}

/// Appended to the directory names of confined sessions.
const CONFINED_SUFFIX: &str = "-confined";

fn settings_dir(
    options: &AgyOptions,
    env: &[(String, String)],
    confined: bool,
) -> Result<PathBuf, Error> {
    if let Some(dir) = &options.settings_dir {
        if !confined {
            return Ok(dir.clone());
        }
        let mut name = dir.file_name().unwrap_or_default().to_os_string();
        name.push(CONFINED_SUFFIX);
        return Ok(dir.with_file_name(name));
    }
    let home = env
        .iter()
        .rev()
        .find(|(k, _)| k == "HOME")
        .map(|(_, v)| PathBuf::from(v))
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
        })
        .ok_or_else(|| start_error("cannot find the home directory"))?;
    Ok(home
        .join(".gemini")
        .join("antigravity-cli")
        .join(cli_dir_name(options, confined)))
}

/// OpenChef's own agy settings (D-015): commands run unasked only inside the read-only,
/// offline sandbox; every escape reaches OpenChef. Confined by OpenChef's sandbox,
/// agy's own cannot apply and agy would run those commands unasked and unsandboxed
/// (S1): there agy's sandbox is off and every command and edit asks OpenChef
/// (`request-review`, m1-findings §11), whose approver applies the mode. Written
/// atomically, and only when the content differs, so concurrent sessions never see a
/// partial file.
fn write_settings(dir: &Path, confined: bool) -> Result<(), Error> {
    let settings = if confined {
        json!({ "enableTerminalSandbox": false, "toolPermission": "request-review" })
    } else {
        json!({ "enableTerminalSandbox": true, "toolPermission": "proceed-in-sandbox" })
    };
    let want = serde_json::to_vec_pretty(&settings)
        .map_err(|e| start_error(format!("encode settings: {e}")))?;
    let path = dir.join("settings.json");
    if std::fs::read(&path).is_ok_and(|have| have == want) {
        return Ok(());
    }
    let fail = |e: std::io::Error| start_error(format!("write settings {}: {e}", path.display()));
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".settings-")
        .suffix(".json")
        .tempfile_in(dir)
        .map_err(fail)?;
    std::io::Write::write_all(&mut tmp, &want).map_err(fail)?;
    tmp.persist(&path).map_err(|e| fail(e.error))?;
    Ok(())
}

/// Refuses workspaces inside the temp tree: agy's sandbox allows writes there without
/// asking (m1-findings §11), so containment would not hold.
fn refuse_temp_dir(dir: &Path) -> Result<(), Error> {
    let abs = std::path::absolute(dir).map_err(|e| start_error(format!("workspace: {e}")))?;
    let abs = std::fs::canonicalize(&abs).unwrap_or(abs);
    let mut roots = vec![std::env::temp_dir()];
    if cfg!(unix) {
        roots.extend(["/tmp", "/var/tmp", "/var/folders"].map(PathBuf::from));
    }
    for root in roots {
        let resolved = std::fs::canonicalize(&root).ok();
        for candidate in std::iter::once(root).chain(resolved) {
            if abs.starts_with(&candidate) {
                return Err(start_error(format!(
                    "workspace {} is inside the temp tree ({}), where agy's sandbox does not contain writes; use a worktree elsewhere",
                    dir.display(),
                    candidate.display()
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        AgyOptions, AgyRuntime, NAME, account_problem, refuse_temp_dir, session_problem,
        settings_dir, write_settings,
    };
    use crate::Runtime as _;

    #[test]
    fn settings_file() {
        let home = tempfile::tempdir().unwrap();
        let env = vec![
            (
                "HOME".to_owned(),
                home.path().to_string_lossy().into_owned(),
            ),
            ("PATH".to_owned(), "/bin".to_owned()),
        ];
        let dir = settings_dir(&AgyOptions::default(), &env, false).unwrap();
        assert_eq!(dir, home.path().join(".gemini/antigravity-cli/openchef"));
        write_settings(&dir, false).unwrap();
        let path = dir.join("settings.json");
        let got: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            got,
            serde_json::json!({"toolPermission": "proceed-in-sandbox", "enableTerminalSandbox": true})
        );
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        write_settings(&dir, false).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified,
            "identical settings were rewritten"
        );
        std::fs::write(&path, r#"{"toolPermission":"always-proceed"}"#).unwrap();
        write_settings(&dir, false).unwrap();
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("proceed-in-sandbox"),
            "tampered settings not restored"
        );
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            1,
            "temp files left behind"
        );
        let custom = home.path().join("custom");
        let options = AgyOptions {
            settings_dir: Some(custom.clone()),
            ..AgyOptions::default()
        };
        assert_eq!(settings_dir(&options, &[], false).unwrap(), custom);
        assert_eq!(
            settings_dir(&options, &[], true).unwrap(),
            home.path().join("custom-confined")
        );
    }

    /// Inside OpenChef's sandbox agy's own cannot apply, and `proceed-in-sandbox` would
    /// run commands unasked and unconfined by agy: a confined session has settings of
    /// its own, in a directory of its own, where every command asks OpenChef.
    #[test]
    fn confined_settings_ask_for_every_command() {
        let home = tempfile::tempdir().unwrap();
        let env = vec![(
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        )];
        let dir = settings_dir(&AgyOptions::default(), &env, true).unwrap();
        assert_eq!(
            dir,
            home.path()
                .join(".gemini/antigravity-cli/openchef-confined")
        );
        write_settings(&dir, true).unwrap();
        let got: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        assert_eq!(
            got,
            serde_json::json!({"toolPermission": "request-review", "enableTerminalSandbox": false})
        );
    }

    #[test]
    fn a_session_without_a_model_is_no_answer() {
        // The exact text of agy 1.6.5 (live, 2026-12-29).
        let note = "\n⚠ failed to construct executor: plan model not specified; you must specify a valid model\n";
        assert!(session_problem(note).is_some_and(|m| m.contains("plan model not specified")));
        let refused = "\n⚠ NOT_FOUND (code 404): Requested entity was not found.\n";
        assert!(session_problem(refused).is_some_and(|m| m.contains("code 404")));
        assert!(session_problem("⚠ The API (code 404): is handled").is_none());
        assert!(session_problem("failed to construct executor: fixed in main.go").is_none());
        assert!(session_problem("⚠ failed to construct executor\nI fixed this error.").is_none());
    }

    #[test]
    fn unverified_account_answer() {
        // The exact text agy 1.5.23 sends when the account needs verification (#195).
        assert!(account_problem("\n⚠ Verification Required\n").is_some());
        assert!(account_problem("Verification required").is_some());
        assert!(account_problem("Verification required for step 2: run the tests").is_none());
        assert!(account_problem("{\"findings\": []}").is_none());
    }

    #[test]
    fn refuses_temp_dir() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            refuse_temp_dir(tmp.path()).is_err(),
            "a workspace in the temp tree was accepted"
        );
        assert!(
            refuse_temp_dir(&std::env::temp_dir()).is_err(),
            "the temp root itself was accepted"
        );
        assert!(
            refuse_temp_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).is_ok(),
            "the repository was refused"
        );
        if cfg!(unix) {
            assert!(
                refuse_temp_dir(Path::new("/tmpfoo/x")).is_ok(),
                "a sibling of /tmp was refused"
            );
        }
    }

    #[test]
    fn defaults() {
        let o = AgyOptions::default();
        assert_eq!(
            (
                o.binary.to_str(),
                o.cli_dir_name.as_str(),
                o.args.as_slice()
            ),
            (Some("agy"), "openchef", &["acp".to_owned()][..])
        );
        assert_eq!(AgyRuntime::default().name(), NAME);
    }
}
