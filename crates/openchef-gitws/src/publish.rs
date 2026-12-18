//! The branch a task's work landed on goes to its remote (D-104, D-110): tasks never push
//! (§8.2), so this is how finished work reaches GitHub.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crate::git::Git;
use crate::{Error, Repo};

/// The longest a push or the making of the repository may take.
const LIMIT: Duration = Duration::from_secs(600);

/// The GitHub repository to make when the project has no remote yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRemote {
    /// `name` or `owner/name`.
    pub name: String,
    /// Anyone can read it; private otherwise.
    pub public: bool,
}

/// What a publish did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The remote's address, without credentials.
    pub remote: String,
    /// The branch that was pushed.
    pub branch: String,
    /// The GitHub repository was made now.
    pub created: bool,
    /// The pushed branch is open in the folder, which holds changes in no commit: they
    /// were not published.
    pub uncommitted: bool,
}

/// Pushes `branch` of `dir`'s repository to `origin`, never by force and no other branch,
/// whichever is checked out. With no `origin`, makes the GitHub repository `new` with the
/// user's `gh` first.
///
/// # Errors
///
/// [`Error::Invalid`] when the branch does not exist, there is nothing to push to, for an
/// unusable name, or when `gh` is missing or refuses; git failures.
pub async fn publish(
    dir: &Path,
    branch: &str,
    new: Option<&NewRemote>,
) -> Result<Published, Error> {
    publish_with(dir, branch, new, &Git::system(), Path::new("gh")).await
}

pub(crate) async fn publish_with(
    dir: &Path,
    branch: &str,
    new: Option<&NewRemote>,
    git: &Git,
    gh: &Path,
) -> Result<Published, Error> {
    let repo = Repo::open(dir).await?;
    let root = repo.root.as_path();
    let full = format!("refs/heads/{branch}");
    // show-ref takes the exact ref only: a name like `main~1` would resolve in rev-parse.
    if git
        .line(root, &["show-ref", "--verify", "--quiet", &full])
        .await
        .is_err()
    {
        return Err(Error::Invalid(format!(
            "the project has no branch {branch} any more, so it cannot be pushed"
        )));
    }
    // A detached head opens no branch, which is an answer here.
    let open = git
        .line(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .ok();
    let uncommitted = open.as_deref() == Some(branch)
        && !git.line(root, &["status", "--porcelain"]).await?.is_empty();
    // Fails without an origin, which is an answer here.
    let origin = git.line(root, &["remote", "get-url", "origin"]).await.ok();
    let created = match (&origin, new) {
        (None, None) => {
            return Err(Error::Invalid(
                "the project is on no remote yet: give the name of the GitHub repository to make"
                    .into(),
            ));
        }
        (None, Some(new)) => {
            create_remote(root, new, gh).await?;
            true
        }
        // The name repeated after a push that failed is the same repository.
        (Some(url), Some(new)) if !same_repository(url, &new.name) => {
            return Err(Error::Invalid(format!(
                "the project has a remote already, {}: call without a name to push there",
                without_credentials(url)
            )));
        }
        (Some(_), _) => false,
    };
    let refspec = format!("{full}:{full}");
    let args = ["push", "--quiet", "--set-upstream", "origin", &refspec];
    tokio::time::timeout(LIMIT, git.run(root, None, &args))
        .await
        .map_err(|_| Error::Invalid("the push took too long and was stopped".into()))??;
    let url = git.line(root, &["remote", "get-url", "origin"]).await?;
    Ok(Published {
        remote: without_credentials(&url),
        branch: branch.to_owned(),
        created,
        uncommitted,
    })
}

/// `gh repo create`, which also adds the remote `origin`.
async fn create_remote(root: &Path, new: &NewRemote, gh: &Path) -> Result<(), Error> {
    if !usable(&new.name) {
        return Err(Error::Invalid(format!(
            "{:?} is no GitHub repository name: letters, digits, - _ and . only",
            new.name
        )));
    }
    let run = tokio::process::Command::new(gh)
        .current_dir(root)
        .args(["repo", "create", &new.name])
        .arg(if new.public { "--public" } else { "--private" })
        .args(["--source", ".", "--remote", "origin"])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(LIMIT, run)
        .await
        .map_err(|_| Error::Invalid("gh took too long and was stopped".into()))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::Invalid(
                    "GitHub's program gh is not installed: the user installs it from https://cli.github.com and signs in once with: gh auth login"
                        .into(),
                )
            } else {
                Error::io("start gh", e)
            }
        })?;
    if out.status.success() {
        return Ok(());
    }
    Err(Error::Invalid(format!(
        "GitHub did not make the repository: {} (if gh is not signed in, the user signs in once with: gh auth login)",
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

/// `name` or `owner/name` in GitHub's characters; never an option of `gh`.
fn usable(name: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && !p.starts_with(['-', '.'])
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match name.split_once('/') {
        Some((owner, repo)) => part(owner) && part(repo),
        None => part(name),
    }
}

/// Whether `url` ends in the repository `name` (`name` or `owner/name`).
fn same_repository(url: &str, name: &str) -> bool {
    let url = url.trim_end_matches('/').trim_end_matches(".git");
    url.strip_suffix(name)
        .is_some_and(|rest| rest.ends_with(['/', ':', '\\']))
}

/// `https://user:token@host/…` without the part before `@`.
fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let host = rest.split('/').next().unwrap_or(rest);
    match host.rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{same_repository, usable, without_credentials};

    #[test]
    fn names_and_addresses() {
        for good in ["blog", "my-blog_2.0", "ada/blog"] {
            assert!(usable(good), "{good}");
        }
        for bad in ["", "--public", "a b", "a/b/c", "/blog", "ada/", "..", "x;y"] {
            assert!(!usable(bad), "{bad}");
        }
        assert!(same_repository("git@github.com:ada/blog.git", "blog"));
        assert!(same_repository("https://github.com/ada/blog", "ada/blog"));
        assert!(!same_repository("https://github.com/ada/my-blog", "blog"));
        assert_eq!(
            without_credentials("https://ada:secret@github.com/ada/blog.git"),
            "https://github.com/ada/blog.git"
        );
        assert_eq!(
            without_credentials("git@github.com:ada/blog.git"),
            "git@github.com:ada/blog.git"
        );
    }
}
