//! A plain folder becomes the user's own git repository (D-103), so tasks there get
//! worktrees and run side by side.

use std::path::Path;

use tokio_util::sync::CancellationToken;

use crate::commit::FALLBACK_IDENTITY;
use crate::git::Git;
use crate::shadow::DEFAULT_EXCLUDES;
use crate::size::{Scope, Size, measure};
use crate::{CONTROL_DIR, Error, Worktree};

/// Left out besides [`DEFAULT_EXCLUDES`]: files that usually hold secrets, which must
/// not enter a history the user may push one day.
const PRIVATE: &[&str] = &[".env", ".env.*", "!.env.example", "*.pem", "*.key"];

/// Build output only beside the file of the tool that writes it; anywhere else a folder of
/// that name may hold sources (D-074), and leaving those out would lose them.
const BUILT_BESIDE: &[(&str, &[&str])] = &[
    ("target/", &["Cargo.toml", "pom.xml"]),
    (
        "build/",
        &[
            "build.gradle",
            "build.gradle.kts",
            "CMakeLists.txt",
            "package.json",
            "pubspec.yaml",
            "pyproject.toml",
            "setup.py",
        ],
    ),
    ("dist/", &["package.json", "pyproject.toml", "setup.py"]),
];

/// Makes `folder`, which is in no repository, a git repository with a first commit of
/// its files. What it leaves out goes to `.git/info/exclude`: no file of the folder is
/// written. A failure leaves the folder as it was.
///
/// # Errors
///
/// [`Error::Invalid`] when the folder has a `.git`, holds another repository or is too
/// big; git and file system failures.
pub async fn create_repository(folder: &Path) -> Result<(), Error> {
    create_with(folder, Git::system()).await
}

pub(crate) async fn create_with(folder: &Path, git: Git) -> Result<(), Error> {
    let git_dir = folder.join(".git");
    // Whatever it is (a broken repository, a link), it is the user's.
    if git_dir.symlink_metadata().is_ok() {
        return Err(Error::Invalid(format!(
            "{} already has a .git",
            folder.display()
        )));
    }
    let made = first_commit(folder, git).await;
    if made.is_err() {
        // Only ours: there was no .git above. A leftover shows up as the refusal above.
        drop(std::fs::remove_dir_all(&git_dir));
    }
    made
}

async fn first_commit(folder: &Path, git: Git) -> Result<(), Error> {
    git.run(folder, None, &["init", "--quiet"]).await?;
    let info = folder.join(".git").join("info");
    std::fs::create_dir_all(&info)
        .map_err(|e| Error::io(format!("create {}", info.display()), e))?;
    let mut excludes: Vec<String> = [DEFAULT_EXCLUDES, PRIVATE]
        .concat()
        .into_iter()
        .filter(|rule| !BUILT_BESIDE.iter().any(|(dir, _)| dir == rule))
        .map(str::to_owned)
        .collect();
    for (dir, manifests) in BUILT_BESIDE {
        if manifests.iter().any(|m| folder.join(m).exists()) {
            excludes.push(format!("/{dir}"));
        }
    }
    std::fs::write(info.join("exclude"), excludes.join("\n") + "\n")
        .map_err(|e| Error::io("write the repository's excludes", e))?;
    let wt = Worktree {
        path: folder.to_path_buf(),
        branch: String::new(),
        git,
        control: folder.join(CONTROL_DIR),
        in_place: true,
    };
    match measure(&wt, Scope::Baseline, &CancellationToken::new()).await? {
        Size::Fits => {}
        Size::TooBig(why) => return Err(Error::Invalid(why)),
        Size::Repository(repo) => {
            return Err(Error::Invalid(format!(
                "{} holds the git repository {}",
                folder.display(),
                repo.display()
            )));
        }
    }
    wt.git.run(folder, None, &["add", "--all"]).await?;
    // Nobody is at a terminal to unlock a signing key.
    let mut args = vec!["-c", "commit.gpgsign=false"];
    if !wt.has_identity().await {
        args.extend(FALLBACK_IDENTITY);
    }
    args.extend([
        "commit",
        "--quiet",
        "--no-verify",
        "--allow-empty",
        "--message=Initial commit",
    ]);
    wt.git.run(folder, None, &args).await?;
    Ok(())
}
