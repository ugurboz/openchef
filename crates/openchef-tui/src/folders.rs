//! Folders requests run in (D-049): what kind a folder is and `/cd`. The project a
//! request names is found by the daemon (`project/find`, D-053).

use std::path::{Path, PathBuf};

/// What kind of folder `dir` is for tasks, shown before the first request.
/// shortcut: a folder with too many files shows as tracked; the daemon decides and
/// `status` shows the real kind — count files here if users are misled.
/// Runs git, so the session asks it off the input loop (#105).
pub async fn kind(dir: &Path) -> String {
    let git = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree", "HEAD"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await;
    // Without a commit there is no HEAD: git fails after it said `true`.
    let (inside, commit) = git.map_or((false, false), |o| {
        (o.stdout.starts_with(b"true"), o.status.success())
    });
    let here = canonical(dir);
    let whole = dir.parent().is_none()
        || here.as_ref().is_some_and(|d| d.parent().is_none())
        || std::env::home_dir().is_some_and(|h| canonical(&h).is_some_and(|h| Some(h) == here));
    if inside && commit {
        "git repository".to_owned()
    } else if inside {
        "new git repository — changes tracked by OpenChef".to_owned()
    } else if whole {
        "home folder — name a project to work in it, or /cd".to_owned()
    } else {
        "folder — changes tracked by OpenChef".to_owned()
    }
}

/// The branch open in `dir`'s repository; `None` outside one and on a detached head.
/// Runs git, as [`kind`].
pub async fn branch(dir: &Path) -> Option<String> {
    let out = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !name.is_empty()).then_some(name)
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::{canonical, kind, resolve};

    #[tokio::test]
    async fn folder_kinds() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            kind(dir.path()).await,
            "folder — changes tracked by OpenChef"
        );
        let git = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            assert!(
                git.args(args)
                    .current_dir(dir.path())
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "--quiet"]);
        assert_eq!(
            kind(dir.path()).await,
            "new git repository — changes tracked by OpenChef"
        );
        let who = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let commit = ["commit", "--quiet", "--allow-empty", "-m", "start"];
        git(&[&who[..], &commit[..]].concat());
        assert_eq!(kind(dir.path()).await, "git repository");
        assert_eq!(
            kind(std::path::Path::new("/")).await,
            "home folder — name a project to work in it, or /cd"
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
}
