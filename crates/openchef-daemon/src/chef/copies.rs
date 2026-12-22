//! D-126: Chef changes the user's folder itself, so before its first change in a turn
//! OpenChef keeps a copy of the folder in a shadow (D-049) of its own, and `take_back`
//! puts the folder back as that copy found it. Only the last turn that changed a folder
//! can be taken back; what the folder held before the take back is kept too.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use openchef_gitws::Tracked;
use tokio_util::sync::CancellationToken;

/// The shadow branch of Chef's copies.
const BRANCH: &str = "openchef/chef";

/// The copies of the folders Chef changes, under `root` (OpenChef's shadow folder).
pub(crate) struct Copies {
    root: PathBuf,
    user_home: Option<PathBuf>,
    /// The folders already kept this turn.
    kept: Mutex<HashSet<PathBuf>>,
    /// One copy at a time: Chef's CLI asks for several edits at once, and the second
    /// must find the first one's copy, not keep its own after an edit.
    keeping: tokio::sync::Mutex<()>,
}

impl Copies {
    pub(crate) fn new(root: PathBuf, user_home: Option<PathBuf>) -> Self {
        Self {
            root,
            user_home,
            kept: Mutex::new(HashSet::new()),
            keeping: tokio::sync::Mutex::new(()),
        }
    }

    /// A new turn: its first change keeps a new copy.
    pub(crate) fn heard(&self) {
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Keeps a copy of `folder` unless this turn already did.
    ///
    /// # Errors
    ///
    /// Why no copy can be kept: a whole home or root folder, one too big, git failing.
    pub(crate) async fn keep(&self, folder: &Path) -> Result<(), String> {
        let _one = self.keeping.lock().await;
        let git_dir = self.git_dir(folder);
        // Taken back since (the tool keeps its own `Copies`): the next change keeps anew.
        if last(&git_dir).exists()
            && self
                .kept
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(folder)
        {
            return Ok(());
        }
        let tracked = openchef_gitws::track_folder(
            folder,
            &git_dir,
            BRANCH,
            self.user_home.as_deref(),
            &CancellationToken::new(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let wt = match tracked {
            Tracked::Shadow(wt) => wt,
            Tracked::Untracked { reason, .. } => return Err(reason),
        };
        let sha = wt
            .snapshot(
                "OpenChef: the folder before Chef changed it",
                "refs/openchef/chef",
            )
            .await
            .map_err(|e| e.to_string())?;
        let kept = format!("{sha}\n{}", project_head(folder).await);
        std::fs::write(last(&git_dir), kept).map_err(|e| e.to_string())?;
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(folder.to_path_buf());
        Ok(())
    }

    /// Puts `folder` back as it was before Chef's last turn that changed it; returns
    /// how to get the folder as it was just now.
    ///
    /// # Errors
    ///
    /// When Chef changed nothing there to take back, when the project got commits since
    /// (a merged task: the copy would take its files out again), or git fails.
    pub(crate) async fn take_back(&self, folder: &Path) -> Result<String, String> {
        let git_dir = self.git_dir(folder);
        let none = || format!("Chef changed nothing in {} to take back", folder.display());
        let kept = std::fs::read_to_string(last(&git_dir)).map_err(|_| none())?;
        let (before, head) = kept.split_once('\n').unwrap_or((&kept, ""));
        if head != project_head(folder).await {
            return Err(format!(
                "{} got commits since your change (a merge, or your change committed), and \
                 the copy from before it would take their files out too: edit your change \
                 back in the files yourself",
                folder.display()
            ));
        }
        let Some(Tracked::Shadow(wt)) =
            openchef_gitws::open_folder(folder, &git_dir, BRANCH).map_err(|e| e.to_string())?
        else {
            return Err(none());
        };
        let saved = wt
            .snapshot(
                "OpenChef: the folder before taking Chef's change back",
                "refs/openchef/undo",
            )
            .await
            .map_err(|e| e.to_string())?;
        wt.restore(before.trim()).await.map_err(|e| e.to_string())?;
        // Taken back once: a second take back would undo nothing of Chef's.
        std::fs::remove_file(last(&git_dir)).map_err(|e| e.to_string())?;
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(folder);
        Ok(format!(
            "git --git-dir \"{}\" --work-tree \"{}\" checkout {saved} -- .",
            git_dir.display(),
            folder.display()
        ))
    }

    /// One shadow per folder, named after its path.
    fn git_dir(&self, folder: &Path) -> PathBuf {
        let path = folder.to_string_lossy();
        // FNV-1a: stable across runs, unlike std's hasher, so a restart finds the copy.
        let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        let name: String = path
            .chars()
            .rev()
            .take(40)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        self.root.join(format!("{name}-{hash:016x}.git"))
    }
}

/// The commit the user's checkout of `folder` is on; empty where there is none.
async fn project_head(folder: &Path) -> String {
    match openchef_gitws::Repo::open(folder).await {
        Ok(repo) => repo.head().await.unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// The file holding the shadow commit of the last copy kept, then the commit the
/// project was on.
fn last(git_dir: &Path) -> PathBuf {
    git_dir.join("chef-last")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::Copies;

    #[tokio::test]
    async fn chefs_last_turn_is_taken_back_and_the_folder_now_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "one\n").unwrap();
        let copies = Copies::new(dir.path().join("shadow"), None);
        assert!(copies.take_back(&folder).await.is_err(), "nothing kept yet");

        copies.heard();
        copies.keep(&folder).await.unwrap();
        std::fs::write(folder.join("a.txt"), "two\n").unwrap();
        copies.keep(&folder).await.unwrap(); // the same turn keeps nothing new
        std::fs::write(folder.join("b.txt"), "new\n").unwrap();

        let recover = copies.take_back(&folder).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.join("a.txt")).unwrap(),
            "one\n"
        );
        assert!(!folder.join("b.txt").exists(), "what Chef added goes");
        assert!(recover.contains("checkout"), "{recover}");
        assert!(copies.take_back(&folder).await.is_err(), "taken back once");
    }

    /// Chef's CLI asks for several edits at once: one copy is kept, from before them all,
    /// and none of the edits is refused.
    #[tokio::test(flavor = "multi_thread")]
    async fn edits_asked_for_at_once_share_one_copy() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        let copies = std::sync::Arc::new(Copies::new(dir.path().join("shadow"), None));
        let mut edits = tokio::task::JoinSet::new();
        for i in 0..4 {
            let (copies, folder) = (std::sync::Arc::clone(&copies), folder.clone());
            edits.spawn(async move {
                copies.keep(&folder).await?;
                std::fs::write(folder.join(format!("{i}.txt")), "new\n").map_err(|e| e.to_string())
            });
        }
        while let Some(edit) = edits.join_next().await {
            edit.unwrap().unwrap();
        }
        copies.take_back(&folder).await.unwrap();
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    /// A merge between Chef's change and the take back: the copy knows nothing of it, so
    /// restoring would take the merged work out of the folder.
    #[tokio::test]
    async fn a_copy_older_than_the_projects_commits_is_not_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "one\n").unwrap();
        openchef_gitws::create_repository(&folder).await.unwrap();
        let copies = Copies::new(dir.path().join("shadow"), None);
        copies.keep(&folder).await.unwrap();
        std::fs::write(folder.join("a.txt"), "two\n").unwrap();
        std::fs::write(folder.join("merged.txt"), "a task's\n").unwrap();
        let repo = openchef_gitws::Repo::open(&folder).await.unwrap();
        repo.commit_files(&["merged.txt".to_owned()], "Merge")
            .await
            .unwrap();
        let err = copies.take_back(&folder).await.unwrap_err();
        assert!(err.contains("got commits since"), "{err}");
        assert!(folder.join("merged.txt").exists());
        let now = std::fs::read_to_string(folder.join("a.txt")).unwrap();
        assert_eq!(now, "two\n", "nothing changed");
    }

    #[tokio::test]
    async fn a_home_folder_is_not_copied() {
        let dir = tempfile::tempdir().unwrap();
        let copies = Copies::new(dir.path().join("shadow"), Some(dir.path().to_path_buf()));
        let err = copies.keep(dir.path()).await.unwrap_err();
        assert!(err.contains("home or root"), "{err}");
    }
}
