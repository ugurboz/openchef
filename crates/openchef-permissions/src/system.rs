//! System and sensitive paths (D-049): outside a git repository an agent may work
//! anywhere, but the operating system's own files, and the user's files that run code
//! or hold secrets, still ask.

use std::path::Path;

use crate::rule::within;

/// Whether `p` (absolute, resolved) belongs to the operating system: `/System`,
/// `/usr` (not `/usr/local`), `/etc`, `~/Library` … on macOS; `/etc`, `/usr`, `/boot`,
/// `/lib*`, `/var/lib` … on Linux; `C:\Windows`, `C:\Program Files*`, `C:\ProgramData`
/// on Windows.
#[must_use]
pub fn is_system(p: &Path, home: &Path) -> bool {
    if cfg!(windows) {
        return windows(p);
    }
    let under = |dir: &str| within(p, Path::new(dir));
    let common = ["/bin", "/sbin", "/etc", "/usr"];
    if common.iter().any(|d| under(d)) && !under("/usr/local") {
        return true;
    }
    if cfg!(target_os = "macos") {
        ["/System", "/Library", "/private/etc"]
            .iter()
            .any(|d| under(d))
            || (under("/var") && !under("/var/folders"))
            || (under("/private/var") && !under("/private/var/folders"))
            || within(p, &home.join("Library"))
    } else {
        ["/boot", "/lib", "/lib32", "/lib64", "/libx32", "/var/lib"]
            .iter()
            .any(|d| under(d))
    }
}

fn windows(p: &Path) -> bool {
    let text = p.to_string_lossy().replace('/', "\\").to_lowercase();
    let Some(first) = below_drive(&text) else {
        return false;
    };
    first == "windows" || first == "programdata" || first.starts_with("program files")
}

/// The first folder below a drive's root, for `C:\x`, `\\?\C:\x`, and the
/// administrative shares `\\host\c$\x` and `\\?\UNC\host\c$\x` that reach the same
/// drive (lowercase, `\`-separated input).
fn below_drive(text: &str) -> Option<&str> {
    let unc = text
        .strip_prefix(r"\\?\unc\")
        .or_else(|| text.strip_prefix(r"\\").filter(|t| !t.starts_with(r"?\")));
    let rest = if let Some(host_share) = unc {
        let mut parts = host_share.splitn(3, '\\');
        let (_host, share) = (parts.next()?, parts.next()?);
        if !(share.len() == 2 && share.ends_with('$')) {
            return None;
        }
        parts.next().unwrap_or("")
    } else {
        let local = text.strip_prefix(r"\\?\").unwrap_or(text);
        local.get(1..).and_then(|r| r.strip_prefix(":\\"))?
    };
    Some(rest.split('\\').next().unwrap_or(""))
}

/// Whether `p` (absolute) is a file whose change runs code later or that holds
/// secrets: anything in a git directory (its hooks and config run on the next git
/// call), the user's dotfiles and dot-directories (shell profiles, `.ssh`, `.aws`,
/// `.gnupg`, `.gitconfig`, `.config/autostart` …), and on Windows the user's `AppData`
/// (the Startup folder among it) and PowerShell profiles. The evaluator asks for these
/// outside a folder task's own folder.
#[must_use]
pub fn is_sensitive(p: &Path, home: &Path) -> bool {
    let path = comparable(p);
    if path.split('/').any(|part| part == ".git") {
        return true;
    }
    let home = comparable(home);
    let Some(rel) = path
        .strip_prefix(home.trim_end_matches('/'))
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    let mut parts = rel.split('/');
    let first = parts.next().unwrap_or("");
    if first.starts_with('.') {
        return true;
    }
    cfg!(windows)
        && (first == "appdata"
            || (first == "documents"
                && parts
                    .next()
                    .is_some_and(|d| d == "windowspowershell" || d == "powershell")))
}

/// Files and folders of a project that make git, an editor or an agent CLI run commands
/// without anyone starting them.
const RUN_BY_ITSELF: &[&str] = &[
    ".husky",
    ".githooks",
    ".vscode",
    ".idea",
    ".devcontainer",
    ".cursor",
    ".codex",
    ".gemini",
    ".qwen",
    ".opencode",
    "opencode.json",
    ".mcp.json",
    ".envrc",
];

/// Whether `p` (absolute) lies in or is one of the project files in `project` that run
/// commands by themselves: the next commit, opening the folder. A task's change to one is
/// reviewed before it lands; a change made in the open checkout is live at once.
#[must_use]
pub fn runs_by_itself(p: &Path, project: &Path) -> bool {
    let (path, project) = (comparable(p), comparable(project));
    path.strip_prefix(project.trim_end_matches('/'))
        .and_then(|r| r.strip_prefix('/'))
        .is_some_and(|rel| rel.split('/').any(|part| RUN_BY_ITSELF.contains(&part)))
}

/// `p` as `/`-separated text without a verbatim prefix, lowercase where file systems
/// usually ignore case (macOS, Windows).
fn comparable(p: &Path) -> String {
    let text = p.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    if cfg!(any(windows, target_os = "macos")) {
        text.to_lowercase()
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[cfg(unix)]
    use super::is_system;
    use super::windows;

    #[test]
    fn project_files_that_run_by_themselves() {
        let root = Path::new("/w/.vscode/shop");
        for p in [".husky/pre-commit", "web/.vscode/tasks.json", ".mcp.json"] {
            assert!(super::runs_by_itself(&root.join(p), root), "{p}");
        }
        for p in ["src/a.py", "husky/a", "docs/.mcp.json.md"] {
            assert!(!super::runs_by_itself(&root.join(p), root), "{p}");
        }
        assert!(!super::runs_by_itself(Path::new("/w/.vscode/x"), root));
    }

    #[cfg(unix)]
    #[test]
    fn unix_system_paths() {
        let home = Path::new("/home/u");
        for p in ["/etc/hosts", "/usr/bin/ls", "/bin/sh", "/sbin"] {
            assert!(is_system(Path::new(p), home), "{p}");
        }
        for p in [
            "/usr/local/bin/x",
            "/home/u/notes.txt",
            "/tmp/x",
            "/opt/app",
        ] {
            assert!(!is_system(Path::new(p), home), "{p}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_system_paths() {
        let home = Path::new("/Users/u");
        for p in [
            "/System/x",
            "/Library/Prefs",
            "/private/etc/hosts",
            "/var/db",
            "/Users/u/Library/Mail",
        ] {
            assert!(is_system(Path::new(p), home), "{p}");
        }
        for p in [
            "/var/folders/x/T/a",
            "/Users/u/Documents/a",
            "/Applications/X.app",
        ] {
            assert!(!is_system(Path::new(p), home), "{p}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_system_paths() {
        let home = Path::new("/home/u");
        for p in ["/boot/vmlinuz", "/lib64/x", "/var/lib/dpkg"] {
            assert!(is_system(Path::new(p), home), "{p}");
        }
        assert!(!is_system(Path::new("/var/tmp/x"), home));
    }

    /// The Windows rules are plain text, so every OS checks them.
    #[test]
    fn windows_system_paths() {
        for p in [
            r"C:\Windows\System32",
            r"c:\program files (x86)\x",
            r"C:\ProgramData\y",
            r"\\?\C:\Windows",
            r"\\localhost\C$\Windows\win.ini",
            r"\\?\UNC\localhost\c$\Program Files\x",
            r"//server/c$/windows",
        ] {
            assert!(windows(Path::new(p)), "{p}");
        }
        for p in [
            r"C:\Users\u\notes.txt",
            r"D:\work",
            r"C:\Programs",
            r"\\server\share\Windows",
            r"\\?\UNC\server\data\windows",
        ] {
            assert!(!windows(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn sensitive_paths() {
        let home = if cfg!(windows) {
            r"C:\Users\u"
        } else {
            "/home/u"
        };
        let at = |rel: &str| Path::new(home).join(rel);
        for rel in [
            ".bashrc",
            ".zshrc",
            ".ssh/authorized_keys",
            ".aws/credentials",
            ".gitconfig",
            ".config/autostart/x.desktop",
            "code/other/.git/hooks/pre-commit",
            "code/other/.git/config",
        ] {
            assert!(super::is_sensitive(&at(rel), Path::new(home)), "{rel}");
        }
        assert!(super::is_sensitive(
            Path::new("/srv/repo/.git/config"),
            Path::new(home)
        ));
        for rel in ["notes.txt", "code/other/src/main.rs", "Documents/a.md"] {
            assert!(!super::is_sensitive(&at(rel), Path::new(home)), "{rel}");
        }
        #[cfg(windows)]
        for rel in [
            r"AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\x.lnk",
            r"Documents\WindowsPowerShell\Microsoft.PowerShell_profile.ps1",
            r"documents\PowerShell\profile.ps1",
        ] {
            assert!(super::is_sensitive(&at(rel), Path::new(home)), "{rel}");
        }
        #[cfg(windows)]
        assert!(super::is_sensitive(
            Path::new(r"\\?\C:\Users\U\.ssh\id_rsa"),
            Path::new(home)
        ));
    }
}
