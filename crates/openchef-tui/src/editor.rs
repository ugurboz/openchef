//! The user's editor for a plan (R6.3, R6.6): `$VISUAL` or `$EDITOR` split with quote
//! rules, and an editor that returns before the user could edit is named.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use openchef_runtime::{ProgramProblem, resolve_program};

/// An editor that returns sooner than this with the text unchanged did not wait.
pub const AT_ONCE: Duration = Duration::from_secs(1);

/// What the TUI says about an editor that returns at once.
pub const AT_ONCE_NOTICE: &str =
    "the editor returned at once; set EDITOR to one that waits (for example \"code --wait\")";

/// Splits an editor command into its words: whitespace separates them; double or single
/// quotes keep a word with spaces (`"C:\Program Files\Notepad++\notepad++.exe" -multiInst`).
/// Backslashes are plain characters, as in Windows paths.
#[must_use]
pub fn split_command(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    for c in command.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            None => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// The edited text without a leading byte order mark, or why it is not one: an editor
/// that came back within [`AT_ONCE`] with the text unchanged opened it somewhere and
/// did not wait (Windows 11 Notepad in an open window).
///
/// # Errors
///
/// [`AT_ONCE_NOTICE`] for such an editor.
pub fn outcome(original: &str, edited: String, took: Duration) -> Result<String, String> {
    // Older Notepad saves UTF-8 with a byte order mark, which JSON does not allow.
    let edited = match edited.strip_prefix('\u{feff}') {
        Some(rest) => rest.to_owned(),
        None => edited,
    };
    if took < AT_ONCE && edited == original {
        return Err(AT_ONCE_NOTICE.to_owned());
    }
    Ok(edited)
}

/// What to start for the editor `program` given its `PATH` lookup: on Windows `code` is
/// a `code.cmd` shim that `Command` does not find by its bare name, so the shim found
/// is started. Unlike an agent CLI (`openchef_runtime::program`), the user's own editor
/// may run through a shim: its only argument is our temporary file.
fn startable(program: &str, found: Result<PathBuf, ProgramProblem>) -> PathBuf {
    match found {
        Ok(path) | Err(ProgramProblem::ScriptShim { shim: path }) => path,
        Err(ProgramProblem::NotFound) => PathBuf::from(program),
    }
}

/// Runs the user's editor (`$VISUAL`, `$EDITOR`, else `vi`, `notepad` on Windows) on a
/// temporary file holding `text` and returns the file's content afterwards. The TUI
/// and `openchef plan edit` both use it.
///
/// # Errors
///
/// Why the editor did not give an edit, as the text shown to the user.
pub fn run(text: &str) -> Result<String, String> {
    let default = if cfg!(windows) { "notepad" } else { "vi" };
    let command = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .ok()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| default.to_owned());
    let mut words = split_command(&command).into_iter();
    let program = words.next().unwrap_or_else(|| default.to_owned());
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let file = std::env::temp_dir().join(format!(
        "openchef-plan-{}-{unique}.json",
        std::process::id()
    ));
    std::fs::write(&file, text).map_err(|e| format!("write {}: {e}", file.display()))?;
    let started = Instant::now();
    let started_program = startable(&program, resolve_program(Path::new(&program)));
    let status = std::process::Command::new(started_program)
        .args(words)
        .arg(&file)
        .status();
    let took = started.elapsed();
    let read = std::fs::read_to_string(&file);
    // The temporary file is ours; failing to remove it leaves only clutter.
    drop(std::fs::remove_file(&file));
    match status {
        Ok(s) if s.success() => {
            let edited = read.map_err(|e| format!("read the plan back: {e}"))?;
            outcome(text, edited, took)
        }
        Ok(s) => Err(format!("{program} exited with {s}")),
        Err(e) => Err(format!("start {program}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::path::PathBuf;

    use openchef_runtime::ProgramProblem;

    use super::{AT_ONCE_NOTICE, outcome, split_command, startable};

    /// On Windows `code` is a `code.cmd` shim, which `Command` does not find by its
    /// bare name: the editor starts the shim the `PATH` lookup found (#206).
    #[test]
    fn an_editor_shim_is_started_by_its_path() {
        let shim = PathBuf::from(r"C:\VS Code\bin\code.cmd");
        assert_eq!(
            startable(
                "code",
                Err(ProgramProblem::ScriptShim { shim: shim.clone() })
            ),
            shim
        );
        let vi = PathBuf::from("/usr/bin/vi");
        assert_eq!(startable("vi", Ok(vi.clone())), vi);
        assert_eq!(
            startable("ed", Err(ProgramProblem::NotFound)),
            PathBuf::from("ed"),
            "not found: Command reports it"
        );
    }

    #[test]
    fn a_quoted_program_path_with_spaces_is_one_word() {
        assert_eq!(
            split_command(r#""C:\Program Files\Notepad++\notepad++.exe" -multiInst -nosession"#),
            [
                r"C:\Program Files\Notepad++\notepad++.exe",
                "-multiInst",
                "-nosession"
            ]
        );
        assert_eq!(split_command("code --wait"), ["code", "--wait"]);
        assert_eq!(
            split_command("vim -c 'set tw=80'  "),
            ["vim", "-c", "set tw=80"]
        );
        assert_eq!(split_command(r"C:\tools\hx.exe"), [r"C:\tools\hx.exe"]);
        assert_eq!(split_command(r#"ed """#), ["ed", ""]);
        assert_eq!(split_command("   "), Vec::<String>::new());
    }

    #[test]
    fn an_editor_that_returns_at_once_is_named() {
        let quick = Duration::from_millis(200);
        assert_eq!(
            outcome("plan", "plan".into(), quick),
            Err(AT_ONCE_NOTICE.to_owned())
        );
        assert_eq!(outcome("plan", "edited".into(), quick), Ok("edited".into()));
        assert_eq!(
            outcome("plan", "plan".into(), Duration::from_secs(5)),
            Ok("plan".into()),
            "looked at and left unchanged"
        );
    }

    #[test]
    fn a_byte_order_mark_is_dropped() {
        let slow = Duration::from_secs(5);
        assert_eq!(
            outcome("{}", "\u{feff}{\"a\":1}".into(), slow),
            Ok("{\"a\":1}".into())
        );
        assert_eq!(
            outcome("{}", "\u{feff}{}".into(), Duration::from_millis(10)),
            Err(AT_ONCE_NOTICE.to_owned()),
            "a mark alone is no edit"
        );
    }
}
