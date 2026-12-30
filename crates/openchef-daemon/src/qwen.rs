//! Qwen Code's own rule for commands (D-169). In its `default` mode it runs what its bash
//! parser calls read-only without a `session/request_permission`, so OpenChef's rules
//! never see the command, and on Windows `cmd.exe` then reads it differently.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// The registry id of Qwen Code.
const ID: &str = "qwen-code";

/// Names the settings file that wins over the user's and the project's. Both of those an
/// agent can write, and a lower file's rule goes when a higher one sets the key to `null`.
const SYSTEM_SETTINGS: &str = "QWEN_CODE_SYSTEM_SETTINGS_PATH";

/// Every command asks; Qwen's own `ask` wins over the user's `allow` rules.
const SETTINGS: &str = r#"{"permissions":{"ask":["Bash"]}}"#;

/// Two sessions that start together write the file one after the other.
static WRITING: Mutex<()> = Mutex::new(());

/// The settings file of one session and the variable that names it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AskSettings {
    /// The folder of the file, which a confined session needs to read.
    pub(crate) dir: PathBuf,
    pub(crate) env: Vec<(String, String)>,
}

/// Writes the settings for a session of `runtime` under `openchef_home`; `None` for any
/// other CLI. It is looked at for every session: without the file nothing would ask.
pub(crate) fn ask_settings(
    runtime: &str,
    openchef_home: &Path,
) -> Result<Option<AskSettings>, String> {
    if runtime != ID {
        return Ok(None);
    }
    let dir = openchef_home.join("sandbox").join("qwen");
    let file = dir.join("settings.json");
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    // A running session may have the same file open: it is written only when it differs.
    if std::fs::read_to_string(&file).is_ok_and(|s| s == SETTINGS) {
        return Ok(Some(settings(dir, &file)));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    openchef_config::write_private_atomic(&file, SETTINGS.as_bytes()).map_err(|e| e.to_string())?;
    Ok(Some(settings(dir, &file)))
}

fn settings(dir: PathBuf, file: &Path) -> AskSettings {
    AskSettings {
        dir,
        env: vec![(
            SYSTEM_SETTINGS.to_owned(),
            file.to_string_lossy().into_owned(),
        )],
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::ask_settings;

    #[test]
    fn every_command_of_qwen_asks() {
        let home = tempfile::tempdir().unwrap();
        let s = ask_settings("qwen-code", home.path()).unwrap().unwrap();
        let file = s.dir.join("settings.json");
        assert_eq!(
            s.env,
            [(
                "QWEN_CODE_SYSTEM_SETTINGS_PATH".to_owned(),
                file.to_string_lossy().into_owned()
            )]
        );
        let read = || -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap()
        };
        assert_eq!(read()["permissions"]["ask"][0], "Bash");

        // A file that was changed or removed is made again for the next session.
        for damage in ["{}", ""] {
            std::fs::write(&file, damage).unwrap();
            assert!(ask_settings("qwen-code", home.path()).unwrap().is_some());
            assert_eq!(read()["permissions"]["ask"][0], "Bash");
        }
        std::fs::remove_dir_all(&s.dir).unwrap();
        assert_eq!(ask_settings("qwen-code", home.path()), Ok(Some(s)));
        assert_eq!(read()["permissions"]["ask"][0], "Bash");
    }

    #[test]
    fn other_agents_keep_their_settings() {
        let home = tempfile::tempdir().unwrap();
        for runtime in ["claude", "opencode", "gemini"] {
            assert_eq!(ask_settings(runtime, home.path()), Ok(None), "{runtime}");
        }
        assert!(!home.path().join("sandbox").exists());
    }

    /// Without the file nothing would ask, so the session does not start.
    #[test]
    fn a_file_that_cannot_be_written_fails_the_session() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("sandbox"), "a file").unwrap();
        assert!(ask_settings("qwen-code", home.path()).is_err());
    }
}
