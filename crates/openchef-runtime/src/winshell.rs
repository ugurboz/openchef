//! The shell an agent runs its commands in on Windows (D-147). The permission rules read
//! a bare command as bash, so an adapter whose agent uses another shell says so in the
//! command it hands on.

/// A shell on Windows, as far as OpenChef knows the agent's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WindowsShell {
    /// Windows PowerShell or pwsh.
    PowerShell,
    /// `cmd.exe`.
    Cmd,
    /// Not known: only what bash, PowerShell and cmd read alike can run unasked.
    #[default]
    Unknown,
}

impl WindowsShell {
    /// `script` as the permission rules expect it from this shell: the shell's command
    /// line, with the script as one word in POSIX quotes. An empty script stays empty,
    /// so the evaluator asks.
    pub(crate) fn command(self, script: &str) -> String {
        if script.is_empty() {
            return String::new();
        }
        let shell = match self {
            Self::PowerShell => "powershell.exe -Command",
            Self::Cmd => "cmd.exe /d /s /c",
            Self::Unknown => "unknown-shell -c",
        };
        format!("{shell} '{}'", script.replace('\'', r"'\''"))
    }

    /// The shell of the ACP registry's agent `id`, read in the agents' sources: Gemini
    /// CLI 0.73 always uses PowerShell; Qwen Code 0.30 what `ComSpec` names, once Git
    /// Bash's variables are emptied (#539).
    #[must_use]
    pub fn of_agent(id: &str, comspec: Option<&str>) -> Self {
        let cmd = comspec.is_none_or(|c| c.to_ascii_lowercase().ends_with("cmd.exe"));
        match id {
            "gemini" => Self::PowerShell,
            "qwen-code" if cmd => Self::Cmd,
            _ => Self::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WindowsShell::{self, Cmd, PowerShell, Unknown};

    #[test]
    fn a_command_names_its_shell() {
        for (shell, want) in [
            (PowerShell, r"powershell.exe -Command 'echo '\''a'\'''"),
            (Cmd, r"cmd.exe /d /s /c 'echo '\''a'\'''"),
            (Unknown, r"unknown-shell -c 'echo '\''a'\'''"),
        ] {
            assert_eq!(shell.command("echo 'a'"), want);
            assert_eq!(shell.command(""), "");
        }
    }

    #[test]
    fn registry_agents_and_their_shells() {
        let cmd = Some(r"C:\Windows\System32\cmd.exe");
        for (id, comspec, want) in [
            ("gemini", cmd, PowerShell),
            ("qwen-code", cmd, Cmd),
            ("qwen-code", None, Cmd),
            ("qwen-code", Some(r"C:\ps\pwsh.exe"), Unknown),
            ("goose", cmd, Unknown),
        ] {
            assert_eq!(
                WindowsShell::of_agent(id, comspec),
                want,
                "{id} {comspec:?}"
            );
        }
    }
}
