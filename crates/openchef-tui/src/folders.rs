//! Folders requests run in (D-049): what kind a folder is, `/cd`, and the project a
//! request names.

use std::path::{Path, PathBuf};

/// What kind of folder `dir` is for tasks, shown before the first request.
/// shortcut: a folder with too many files shows as tracked; the daemon decides and
/// `status` shows the real kind — count files here if users are misled.
/// Runs git, so the session asks it off the input loop (#105).
pub async fn kind(dir: &Path) -> String {
    let inside = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .is_ok_and(|o| o.status.success() && o.stdout.starts_with(b"true"));
    let here = canonical(dir);
    let whole = dir.parent().is_none()
        || here.as_ref().is_some_and(|d| d.parent().is_none())
        || std::env::home_dir().is_some_and(|h| canonical(&h).is_some_and(|h| Some(h) == here));
    if inside {
        "git repository".to_owned()
    } else if whole {
        "large folder — not tracked".to_owned()
    } else {
        "folder — changes tracked by OpenChef".to_owned()
    }
}

/// `~/x` under the user's home; other paths as given.
#[must_use]
pub fn expand(p: &str) -> PathBuf {
    match (
        p.strip_prefix("~/").or_else(|| (p == "~").then_some("")),
        std::env::home_dir(),
    ) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// The folder `/cd <arg>` moves to from `cwd`.
///
/// # Errors
///
/// When it is not an existing folder, for the user.
pub fn resolve(arg: &str, cwd: &Path) -> Result<PathBuf, String> {
    let p = cwd.join(expand(arg.trim()));
    canonical(&p)
        .filter(|d| d.is_dir())
        .ok_or_else(|| format!("/cd: {} is not a folder", p.display()))
}

/// `p` resolved, spelled as the user and the daemon spell it: without the verbatim
/// prefix `canonicalize` adds on Windows (`\\?\C:\x` is `C:\x`).
#[must_use]
pub fn canonical(p: &Path) -> Option<PathBuf> {
    let p = p.canonicalize().ok()?;
    if !cfg!(windows) {
        return Some(p);
    }
    let text = p.to_string_lossy().into_owned();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return Some(PathBuf::from(format!(r"\\{rest}")));
    }
    Some(match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        Some(_) | None => p,
    })
}

/// The folder a request names, other than `cwd`: an existing `~/…` or `/…` path, or a
/// project (a folder under one of `roots`) whose name appears as a word. A bare root
/// (`/` in "3 / 4", `C:\`) is never offered.
#[must_use]
pub fn named(prompt: &str, cwd: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let trim = |w: &str| {
        w.trim_matches(|c: char| ",.;:!?\"'()`".contains(c))
            .to_owned()
    };
    let words: Vec<String> = prompt.split_whitespace().map(trim).collect();
    let paths = words
        .iter()
        .filter(|w| w.starts_with("~/") || w.starts_with('/') || Path::new(w).is_absolute())
        .filter_map(|w| canonical(&expand(w)))
        .filter(|d| d.is_dir() && d.parent().is_some());
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let projects = roots.iter().flat_map(|root| {
        std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .is_some_and(|n| n.chars().count() >= 3 && lower.contains(&n))
            })
            .filter_map(|p| canonical(&p))
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>()
    });
    let here = canonical(cwd).unwrap_or_else(|| cwd.to_path_buf());
    paths.chain(projects).find(|d| *d != here)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::{canonical, kind, named, resolve};

    #[tokio::test]
    async fn folder_kinds() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            kind(dir.path()).await,
            "folder — changes tracked by OpenChef"
        );
        let made = std::process::Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(made.success());
        assert_eq!(kind(dir.path()).await, "git repository");
        assert_eq!(
            kind(std::path::Path::new("/")).await,
            "large folder — not tracked"
        );
    }

    #[test]
    fn cd_resolves_relative_and_refuses_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("f.txt"), "").unwrap();
        let sub = resolve("sub", dir.path()).unwrap();
        assert_eq!(sub, canonical(&dir.path().join("sub")).unwrap());
        assert!(
            !sub.to_string_lossy().starts_with(r"\\?\"),
            "no verbatim prefix: {}",
            sub.display()
        );
        assert_eq!(resolve("..", &sub).unwrap(), canonical(dir.path()).unwrap());
        assert!(
            resolve("f.txt", dir.path())
                .unwrap_err()
                .contains("not a folder")
        );
        assert!(resolve("missing", dir.path()).is_err());
    }

    #[test]
    fn requests_name_projects_and_paths() {
        let root = tempfile::tempdir().unwrap();
        for p in ["sahabook", "ab", "other"] {
            std::fs::create_dir(root.path().join(p)).unwrap();
        }
        let roots = [root.path().to_path_buf()];
        let cwd = root.path().join("other");
        let found = named("fix the login bug in SahaBook, please", &cwd, &roots).unwrap();
        assert_eq!(found.file_name().unwrap(), "sahabook");
        assert!(
            named("make ab faster", &cwd, &roots).is_none(),
            "short names are words"
        );
        assert!(named("tidy other", &cwd, &roots).is_none(), "already there");
        let path = format!("look at {}/sahabook.", root.path().display());
        let by_path = named(&path, &cwd, &roots).unwrap();
        assert_eq!(by_path, canonical(&root.path().join("sahabook")).unwrap());
        assert!(named("nothing here", &cwd, &roots).is_none());
        assert!(
            named("split it 3 / 4", &cwd, &roots).is_none(),
            "a bare root is not a folder offer"
        );
    }
}
