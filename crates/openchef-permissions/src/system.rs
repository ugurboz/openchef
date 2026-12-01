//! System paths (D-049): outside a git repository an agent may work anywhere, but
//! changing or reading the operating system's own files still asks.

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
    let text = text.strip_prefix(r"\\?\").unwrap_or(&text);
    let Some(rest) = text.get(1..).filter(|r| r.starts_with(":\\")) else {
        return false;
    };
    let first = rest[2..].split('\\').next().unwrap_or("");
    first == "windows" || first == "programdata" || first.starts_with("program files")
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[cfg(unix)]
    use super::is_system;
    use super::windows;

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
        ] {
            assert!(windows(Path::new(p)), "{p}");
        }
        for p in [r"C:\Users\u\notes.txt", r"D:\work", r"C:\Programs"] {
            assert!(!windows(Path::new(p)), "{p}");
        }
    }
}
