//! D-126: Chef changes the user's folder itself, so before its first change in a turn
//! OpenChef keeps a copy of the folder in a shadow (D-049) of its own, and one more when
//! the turn ends. `take_back` puts the files that differ between the two back; what the
//! user did afterwards stays. Only the last turn that changed a folder can be taken back;
//! what the folder held before the take back is kept too.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use openchef_gitws::{Inside, TakenOut, Tracked};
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

/// What a take back did.
#[derive(Debug)]
pub(crate) struct TakenBack {
    /// The files put back, relative to the folder.
    pub(crate) files: Vec<String>,
    /// The command that brings back what the folder held just before.
    pub(crate) recover: String,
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
    pub(crate) fn begins(&self) {
        self.kept().clear();
    }

    /// The turn is over: records how it left each folder it changed, so a take back can
    /// tell its changes from what the user does afterwards.
    pub(crate) async fn ends(&self) {
        let _one = self.keeping.lock().await;
        let folders: Vec<PathBuf> = self.kept().drain().collect();
        for folder in folders {
            // Without it the take back covers everything until now, and says which files.
            if let Err(e) = self.record_end(&folder).await {
                crate::clis::eprintln_note(&format!(
                    "daemon: the end of Chef's turn in {} was not recorded: {e}",
                    folder.display()
                ));
            }
        }
    }

    async fn record_end(&self, folder: &Path) -> Result<(), String> {
        let git_dir = self.git_dir(folder);
        // Taken back within the turn: nothing is left to tell apart.
        let Ok(kept) = std::fs::read_to_string(last(&git_dir)) else {
            return Ok(());
        };
        let Some(Tracked::Shadow(wt)) =
            openchef_gitws::open_folder(folder, &git_dir, BRANCH).map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        let after = wt
            .snapshot(
                "OpenChef: the folder after Chef changed it",
                "refs/openchef/chef",
            )
            .await
            .map_err(|e| e.to_string())?;
        let before = kept.lines().next().unwrap_or_default();
        if wt.changed_since(before).await.map_err(|e| e.to_string())? {
            std::fs::write(last(&git_dir), format!("{kept}\n{after}"))
        } else if earlier(&git_dir).exists() {
            // It only ran something: the change to take back is still the one before.
            std::fs::rename(earlier(&git_dir), last(&git_dir))
        } else {
            std::fs::remove_file(last(&git_dir))
        }
        .map_err(|e| e.to_string())
    }

    fn kept(&self) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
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
        if last(&git_dir).exists() && self.kept().contains(folder) {
            return Ok(());
        }
        let tracked = openchef_gitws::track_folder(
            folder,
            &git_dir,
            BRANCH,
            self.user_home.as_deref(),
            // A submodule or a clone is no reason to refuse the project.
            Inside::Skip,
            &CancellationToken::new(),
        )
        .await
        .map_err(|e| e.to_string())?;
        let wt = match tracked {
            Tracked::Shadow(wt) => wt,
            Tracked::Untracked { reason, .. } => {
                // Measured again next time: the user may have cleaned up by then.
                openchef_gitws::forget_folder(&git_dir);
                return Err(reason);
            }
        };
        // It may have grown since the first copy.
        if let Some(why) = wt
            .outgrown(&CancellationToken::new())
            .await
            .map_err(|e| e.to_string())?
        {
            return Err(why);
        }
        let sha = wt
            .snapshot(
                "OpenChef: the folder before Chef changed it",
                "refs/openchef/chef",
            )
            .await
            .map_err(|e| e.to_string())?;
        // The turn before stays at hand until this one changes something.
        drop(std::fs::rename(last(&git_dir), earlier(&git_dir)));
        let kept = format!("{sha}\n{}", project_head(folder).await);
        std::fs::write(last(&git_dir), kept).map_err(|e| e.to_string())?;
        self.kept().insert(folder.to_path_buf());
        Ok(())
    }

    /// Puts the files Chef's last turn changed in `folder` back as they were before it.
    /// What the user changed since stays.
    ///
    /// # Errors
    ///
    /// When Chef changed nothing there to take back, when one of those files changed
    /// again since, when the project got commits since (a merged task: the copy would
    /// take its files out again), or git fails.
    pub(crate) async fn take_back(&self, folder: &Path) -> Result<TakenBack, String> {
        let _one = self.keeping.lock().await;
        let git_dir = self.git_dir(folder);
        let none = || {
            format!(
                "Chef changed nothing in {} to take back (files git ignores and repositories \
                 inside the folder are not covered)",
                folder.display()
            )
        };
        let kept = std::fs::read_to_string(last(&git_dir)).map_err(|_| none())?;
        let mut lines = kept.lines();
        let mut line = || lines.next().unwrap_or_default().trim();
        let (before, head, after) = (line(), line(), line());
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
        // The turn still runs, or OpenChef stopped within it: it ends now.
        let after = if after.is_empty() { &saved } else { after };
        let files = match wt.take_out(before, after, &saved).await {
            Ok(TakenOut::Files(files)) if files.is_empty() => return Err(none()),
            Ok(TakenOut::Files(files)) => files,
            Ok(TakenOut::ChangedSince(files)) => {
                return Err(format!(
                    "{} changed again after your turn, and taking your change back would \
                     lose that: edit your part back in the file yourself",
                    files.join(", ")
                ));
            }
            Err(e) => return Err(e.to_string()),
        };
        // Taken back once: a second take back would undo nothing of Chef's.
        std::fs::remove_file(last(&git_dir)).map_err(|e| e.to_string())?;
        drop(std::fs::remove_file(earlier(&git_dir)));
        self.kept().remove(folder);
        let recover = format!(
            "git --git-dir \"{}\" --work-tree \"{}\" checkout {saved} -- .",
            git_dir.display(),
            folder.display()
        );
        Ok(TakenBack { files, recover })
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

/// The file holding three lines: the shadow commit from before Chef's change, the commit
/// the project was on, and the shadow commit from the end of that turn, once it ended.
fn last(git_dir: &Path) -> PathBuf {
    git_dir.join("chef-last")
}

/// [`last`] of the turn before, until the turn under way changes something.
fn earlier(git_dir: &Path) -> PathBuf {
    git_dir.join("chef-earlier")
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

        copies.begins();
        copies.keep(&folder).await.unwrap();
        std::fs::write(folder.join("a.txt"), "two\n").unwrap();
        copies.keep(&folder).await.unwrap(); // the same turn keeps nothing new
        std::fs::write(folder.join("b.txt"), "new\n").unwrap();

        let recover = copies.take_back(&folder).await.unwrap().recover;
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

    /// Only what Chef's turn changed is taken back: the user's later work stays, and a
    /// file both changed is not put back over the user's version.
    #[tokio::test]
    async fn what_the_user_did_after_chefs_turn_stays() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        let write = |f: &str, t: &str| std::fs::write(folder.join(f), t).unwrap();
        let read = |f: &str| std::fs::read_to_string(folder.join(f)).unwrap_or_default();
        write("a.txt", "one\n");
        write("b.txt", "one\n");
        let copies = Copies::new(dir.path().join("shadow"), None);
        copies.begins();
        copies.keep(&folder).await.unwrap();
        write("a.txt", "chef\n");
        write("new.txt", "chef\n");
        copies.ends().await;
        write("b.txt", "user\n");
        write("notes.md", "user\n");

        let back = copies.take_back(&folder).await.unwrap();
        assert_eq!(back.files, ["a.txt", "new.txt"]);
        assert_eq!(
            (read("a.txt"), read("b.txt")),
            ("one\n".into(), "user\n".into())
        );
        assert!(!folder.join("new.txt").exists());
        assert_eq!(read("notes.md"), "user\n");

        copies.begins();
        copies.keep(&folder).await.unwrap();
        write("a.txt", "chef\n");
        copies.ends().await;
        write("a.txt", "chef and user\n");
        let err = copies.take_back(&folder).await.unwrap_err();
        assert!(err.contains("a.txt"), "{err}");
        assert_eq!(read("a.txt"), "chef and user\n", "nothing changed");
    }

    /// The turn that only ran the tests is not the one the user means.
    #[tokio::test]
    async fn a_turn_that_changed_nothing_keeps_the_one_before() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        let copies = Copies::new(dir.path().join("shadow"), None);
        copies.begins();
        copies.keep(&folder).await.unwrap();
        std::fs::write(folder.join("a.txt"), "x\n").unwrap();
        copies.ends().await;
        copies.begins();
        copies.keep(&folder).await.unwrap();
        copies.ends().await;
        assert_eq!(copies.take_back(&folder).await.unwrap().files, ["a.txt"]);
        assert!(copies.take_back(&folder).await.is_err(), "only once");
    }

    /// A submodule in the project: Chef still works there, and its files stay out of the
    /// copy and of a take back.
    #[tokio::test]
    async fn a_repository_inside_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        for lib in ["lib one", "libs/[x]"] {
            let lib = folder.join(lib);
            std::fs::create_dir_all(&lib).unwrap();
            let git = tokio::process::Command::new("git")
                .args(["init", "--quiet"])
                .current_dir(&lib)
                .status();
            assert!(git.await.unwrap().success());
            std::fs::write(lib.join("own.txt"), "x\n").unwrap();
        }
        let copies = Copies::new(dir.path().join("shadow"), None);
        copies.begins();
        copies.keep(&folder).await.unwrap();
        std::fs::write(folder.join("a.txt"), "x\n").unwrap();
        std::fs::write(folder.join("lib one/own.txt"), "y\n").unwrap();
        copies.ends().await;
        assert_eq!(copies.take_back(&folder).await.unwrap().files, ["a.txt"]);
        let own = std::fs::read_to_string(folder.join("lib one/own.txt")).unwrap();
        assert_eq!(own, "y\n");
    }

    /// Too big once is not too big for ever.
    #[tokio::test]
    async fn a_folder_cleaned_up_is_measured_again() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        let big = folder.join("video.mov");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(openchef_gitws::MAX_BYTES + 1).unwrap();
        let copies = Copies::new(dir.path().join("shadow"), None);
        copies.begins();
        assert!(copies.keep(&folder).await.is_err());
        std::fs::remove_file(&big).unwrap();
        copies.keep(&folder).await.unwrap();
    }

    /// A turn without a message of the user (a task ended) keeps its own copy: what came
    /// before it is not taken back with it.
    #[tokio::test]
    async fn each_turn_is_taken_back_alone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        let copies = Copies::new(dir.path().join("shadow"), None);
        for f in ["first.txt", "second.txt"] {
            copies.begins();
            copies.keep(&folder).await.unwrap();
            std::fs::write(folder.join(f), "x\n").unwrap();
            copies.ends().await;
        }
        copies.take_back(&folder).await.unwrap();
        assert!(folder.join("first.txt").exists());
        assert!(!folder.join("second.txt").exists());
    }

    /// Chef drops a line of `.gitignore`: the files it hid were never Chef's.
    #[tokio::test]
    async fn files_that_were_ignored_are_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("p");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(".gitignore"), "prod.env\n").unwrap();
        std::fs::write(folder.join("prod.env"), "secret\n").unwrap();
        let copies = Copies::new(dir.path().join("shadow"), None);
        copies.begins();
        copies.keep(&folder).await.unwrap();
        std::fs::write(folder.join(".gitignore"), "\n").unwrap();
        copies.ends().await;
        copies.take_back(&folder).await.unwrap();
        let rules = std::fs::read_to_string(folder.join(".gitignore")).unwrap();
        assert_eq!(rules, "prod.env\n");
        assert!(folder.join("prod.env").exists());
    }

    #[tokio::test]
    async fn a_home_folder_is_not_copied() {
        let dir = tempfile::tempdir().unwrap();
        let copies = Copies::new(dir.path().join("shadow"), Some(dir.path().to_path_buf()));
        let err = copies.keep(dir.path()).await.unwrap_err();
        assert!(err.contains("home or root"), "{err}");
    }
}
