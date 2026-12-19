//! Opening a project's web page in the browser (#603), for a user who does not know where
//! `index.html` is or what to do with it.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::sync::mpsc;

use crate::app::Msg;

/// The page in project folder `repo` that a browser can show as it is.
pub(crate) fn of(repo: &str) -> Option<PathBuf> {
    let page = Path::new(repo).join("index.html");
    (!repo.is_empty() && page.is_file()).then_some(page)
}

/// The system's own opener: the file is an argument, never part of a shell line.
const OPENER: &str = if cfg!(windows) {
    "explorer"
} else if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// Opens `page` with the system's opener in its own task; what came of it reaches the
/// user through `back`.
pub(crate) fn spawn_open(page: PathBuf, back: mpsc::Sender<Msg>) {
    drop(tokio::spawn(async move {
        let ran = tokio::process::Command::new(OPENER)
            .arg(&page)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let shown = page.display();
        // Explorer returns 1 also when it opened the file.
        let msg = if ran.is_ok_and(|s| s.success() || cfg!(windows)) {
            Msg::Acted(format!("opened {shown} in the browser"))
        } else {
            Msg::Failed(format!("no browser opened; open this file in one: {shown}"))
        };
        // The TUI may have closed meanwhile; then nobody reads it.
        let _read = back.send(msg).await;
    }));
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_project_has_a_page_only_with_an_index_at_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_str().unwrap();
        assert_eq!(super::of(repo), None);
        assert_eq!(super::of(""), None);
        std::fs::write(dir.path().join("index.html"), "<p>hi</p>").unwrap();
        assert_eq!(super::of(repo), Some(dir.path().join("index.html")));
    }
}
