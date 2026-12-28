//! Running git with a controlled environment, and the user's repository.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::Error;

/// Executes git with a controlled environment.
#[derive(Debug, Clone)]
pub(crate) struct Git {
    program: PathBuf,
    env: Vec<(OsString, OsString)>,
    /// Global options before the command (`-c key=value`).
    options: Vec<OsString>,
    /// Set when the work tree is an agent's ([`Git::pinned`]): its git directories.
    agents: Option<GitDirs>,
}

/// Settings git reads for one worktree alone, in its admin directory, when the repository
/// has `extensions.worktreeConfig` (a sparse checkout turns it on).
const OWN_SETTINGS: &str = "config.worktree";

/// Where hooks are looked up for a task worktree: a path that can hold no hook, so
/// even the `post-commit` hook `commit --no-verify` still runs is never found.
#[cfg(unix)]
pub(crate) const NO_HOOKS: &str = "/dev/null";
#[cfg(not(unix))]
pub(crate) const NO_HOOKS: &str = "NUL";

/// Drops variables that would redirect git (`GIT_DIR`, `GIT_WORK_TREE`,
/// `GIT_INDEX_FILE`, …) and makes output stable and non-interactive.
pub(crate) fn git_env(
    from: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut out: Vec<(OsString, OsString)> = from
        .into_iter()
        .filter(|(k, _)| {
            let up = k.to_string_lossy().to_uppercase();
            !(up.starts_with("GIT_") || up == "LC_ALL" || up == "LANG" || up == "LANGUAGE")
        })
        .collect();
    for (k, v) in [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("LC_ALL", "C"),
        ("GIT_OPTIONAL_LOCKS", "0"),
    ] {
        out.push((k.into(), v.into()));
    }
    out
}

impl Git {
    /// git from `PATH` with the process environment, cleaned.
    pub(crate) fn system() -> Self {
        Self {
            program: PathBuf::from("git"),
            env: git_env(std::env::vars_os()),
            options: Vec::new(),
            agents: None,
        }
    }

    /// git from `PATH` with exactly `env` (already cleaned, plus any redirection).
    pub(crate) fn from_env(env: Vec<(OsString, OsString)>) -> Self {
        Self {
            program: PathBuf::from("git"),
            env,
            options: Vec::new(),
            agents: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_env(env: Vec<(OsString, OsString)>) -> Self {
        Self::from_env(env)
    }

    /// This git pinned to a linked worktree's directories, which OpenChef worked out
    /// from the repository: the agent can rewrite the worktree's `.git` file and its
    /// admin directory's `commondir`, so git must follow neither. No file system monitor
    /// runs, whatever the repository's configuration says. Nor does git enter a repository
    /// inside the work tree: the agent wrote its configuration, which names commands.
    pub(crate) fn pinned(&self, dirs: &GitDirs, work_tree: &Path) -> Self {
        let mut env = self.env.clone();
        for (k, v) in [
            ("GIT_DIR", dirs.admin.as_os_str()),
            ("GIT_COMMON_DIR", dirs.common.as_os_str()),
            ("GIT_WORK_TREE", work_tree.as_os_str()),
        ] {
            env.push((k.into(), v.to_owned()));
        }
        let mut git = self.unattended();
        git.env = env;
        git.agents = Some(dirs.clone());
        for o in [
            "core.fsmonitor=false",
            "submodule.recurse=false",
            "diff.submodule=short",
        ] {
            git.options.extend(["-c", o].map(OsString::from));
        }
        git
    }

    /// This git with nobody at a terminal: no hook runs (one may come from the branch
    /// being merged, which an agent wrote) and no signing key is asked for.
    pub(crate) fn unattended(&self) -> Self {
        let mut git = self.clone();
        let no_hooks = format!("core.hooksPath={NO_HOOKS}");
        for o in [no_hooks.as_str(), "commit.gpgsign=false"] {
            git.options
                .extend([OsString::from("-c"), OsString::from(o)]);
        }
        git
    }

    /// Refuses a worktree whose own settings are not the user's: a sandboxed agent can
    /// write that file, and a filter named there would run with the daemon's rights.
    /// Sparse checkout settings, which only choose files, may differ.
    async fn check_own_settings(&self, dirs: &GitDirs) -> Result<(), Error> {
        let own = dirs.admin.join(OWN_SETTINGS);
        if std::fs::symlink_metadata(&own).is_err() {
            return Ok(());
        }
        let users = self.settings(&dirs.common.join(OWN_SETTINGS)).await?;
        for entry in self.settings(&own).await? {
            let key = entry.lines().next().unwrap_or_default();
            let sparse = [
                "core.sparsecheckout",
                "core.sparsecheckoutcone",
                "index.sparse",
            ];
            if !sparse.contains(&key) && !users.contains(&entry) {
                return Err(Error::Invalid(format!(
                    "{} sets {key}, which the repository's own {OWN_SETTINGS} does not: \
                     OpenChef does not run git with it",
                    own.display()
                )));
            }
        }
        Ok(())
    }

    /// The `key\nvalue` entries of the settings file `file`, none when there is no such
    /// file. An `include` is an entry like any other and is not followed.
    async fn settings(&self, file: &Path) -> Result<Vec<String>, Error> {
        if !file.exists() {
            return Ok(Vec::new());
        }
        let path = file.to_string_lossy();
        let args = ["config", "--file", &path, "--list", "-z"];
        let dir = file.parent().unwrap_or(file);
        let out = self
            .command(dir, &args)
            .output()
            .await
            .map_err(spawn_failed)?;
        if !out.status.success() {
            return Err(failed(&args, out.status, &out.stderr));
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect())
    }

    /// Runs git in `dir` and returns stdout.
    pub(crate) async fn run(
        &self,
        dir: &Path,
        stdin: Option<&[u8]>,
        args: &[&str],
    ) -> Result<Vec<u8>, Error> {
        self.run_until(dir, stdin, args, &CancellationToken::new())
            .await
    }

    /// [`Git::run`] that stops git when `cancel` fires: a long `add` of a large
    /// folder must not hold up a stopping daemon.
    pub(crate) async fn run_until(
        &self,
        dir: &Path,
        stdin: Option<&[u8]>,
        args: &[&str],
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, Error> {
        if let Some(dirs) = &self.agents {
            self.check_own_settings(dirs).await?;
        }
        let mut cmd = self.command(dir, args);
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd.spawn().map_err(spawn_failed)?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input)
                .await
                .map_err(|e| Error::io("write to git", e))?;
            drop(pipe); // EOF
        }
        let out = tokio::select! {
            out = child.wait_with_output() => out.map_err(|e| Error::io("wait for git", e))?,
            // The child is dropped with the other branch and killed (`kill_on_drop`).
            () = cancel.cancelled() => return Err(Error::Cancelled),
        };
        if out.status.success() {
            return Ok(out.stdout);
        }
        Err(failed(args, out.status, &out.stderr))
    }

    /// git in `dir` with the same environment and options as [`Git::run`]: no stdin,
    /// stdout and stderr piped, killed when dropped.
    pub(crate) fn command(&self, dir: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.arg("-C")
            .arg(dir)
            .args(["-c", "core.quotePath=false"])
            .args(&self.options);
        let (command, rest) = args.split_at(args.len().min(1));
        cmd.args(command);
        // An option, not a setting: the agent's `.gitmodules` wins over a setting. A new
        // commit in the repository inside still shows.
        if self.agents.is_some() && matches!(command, ["status" | "diff"]) {
            cmd.arg("--ignore-submodules=dirty");
        }
        cmd.args(rest)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    /// Runs git and returns trimmed stdout.
    pub(crate) async fn line(&self, dir: &Path, args: &[&str]) -> Result<String, Error> {
        let out = self.run(dir, None, args).await?;
        Ok(String::from_utf8_lossy(&out).trim().to_owned())
    }
}

/// git's failure: what it said, or its exit status when it said nothing.
pub(crate) fn failed(args: &[&str], status: std::process::ExitStatus, stderr: &[u8]) -> Error {
    let stderr = String::from_utf8_lossy(stderr).trim().to_owned();
    Error::Git {
        args: args.join(" "),
        stderr: if stderr.is_empty() {
            status.to_string()
        } else {
            stderr
        },
    }
}

/// git could not be started.
pub(crate) fn spawn_failed(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        Error::GitNotFound(e)
    } else {
        Error::io("start git", e)
    }
}

/// A linked worktree's git directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitDirs {
    /// Its own admin directory, `<common>/worktrees/<name>` (`HEAD`, index).
    pub admin: PathBuf,
    /// The repository's common directory (objects, refs, config, hooks).
    pub common: PathBuf,
}

/// The git directories of `worktree`, a linked worktree of the repository whose main
/// working tree is `root`. Worked out from the repository, never from the worktree's
/// own `.git` file, which whoever works in the worktree can rewrite to point anywhere:
/// the admin directory is the one under `<common>/worktrees` whose `gitdir` file names
/// `worktree`. `None` unless exactly one does.
#[must_use]
pub fn linked_git_dirs(root: &Path, worktree: &Path) -> Option<GitDirs> {
    let common = common_dir(root)?;
    let mut found = std::fs::read_dir(common.join("worktrees"))
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|admin| names(admin, worktree));
    let admin = found.next()?;
    if found.next().is_some() {
        return None;
    }
    Some(GitDirs { admin, common })
}

/// The common directory of the repository whose main working tree is `root`: its
/// `.git` directory, or where a `.git` file sends it (a separate git directory). The
/// main working tree is the user's checkout, never writable by a sandboxed agent.
fn common_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let dir = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    Some(if dir.is_absolute() {
        dir
    } else {
        root.join(dir)
    })
}

/// Whether the admin directory `admin` belongs to `worktree`: its `gitdir` file holds
/// the path of the worktree's `.git` file.
fn names(admin: &Path, worktree: &Path) -> bool {
    std::fs::read_to_string(admin.join("gitdir")).is_ok_and(|text| {
        Path::new(text.trim())
            .parent()
            .is_some_and(|tree| crate::worktree::same_path(tree, worktree))
    })
}

/// The user's repository.
#[derive(Debug, Clone)]
pub struct Repo {
    /// The absolute path of the main working tree.
    pub root: PathBuf,
    pub(crate) git: Git,
}

impl Repo {
    /// Finds the repository containing `dir`. A linked worktree resolves to its main
    /// working tree, so tasks started anywhere in a repository share one repo id.
    ///
    /// # Errors
    ///
    /// [`Error::NotRepository`] outside a (non-bare) working tree; [`Error::GitNotFound`].
    pub async fn open(dir: &Path) -> Result<Self, Error> {
        Self::open_with(dir, Git::system()).await
    }

    pub(crate) async fn open_with(dir: &Path, git: Git) -> Result<Self, Error> {
        let not_repo = |reason: String| Error::NotRepository {
            path: dir.to_path_buf(),
            reason,
        };
        let common = match git
            .line(
                dir,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await
        {
            Ok(c) => PathBuf::from(c),
            Err(Error::GitNotFound(e)) => return Err(Error::GitNotFound(e)),
            Err(e) => return Err(not_repo(e.to_string())),
        };
        match git.line(dir, &["rev-parse", "--is-bare-repository"]).await {
            Ok(bare) if bare == "false" => {}
            Ok(_) => return Err(not_repo("bare repository".into())),
            Err(e) => return Err(not_repo(e.to_string())),
        }
        let root = if common.file_name().is_some_and(|n| n == ".git") {
            common.parent().map(Path::to_path_buf).unwrap_or(common)
        } else {
            // Unusual layout (separate git dir): fall back to this tree's top level.
            PathBuf::from(
                git.line(dir, &["rev-parse", "--show-toplevel"])
                    .await
                    .map_err(|e| not_repo(e.to_string()))?,
            )
        };
        // Resolve symlinks (macOS /var → /private/var) so every entry point agrees. On
        // Windows canonical paths carry a `\\?\` prefix git does not need; git's own
        // spelling is already stable there.
        #[cfg(unix)]
        let root = std::fs::canonicalize(&root).unwrap_or(root);
        Ok(Self { root, git })
    }

    /// A stable identifier for paths under `~/.openchef/worktrees`: the sanitized
    /// directory name and 12 hex digits of the root's SHA-256.
    #[must_use]
    pub fn id(&self) -> String {
        let digest = Sha256::digest(self.root.to_string_lossy().as_bytes());
        let hex = digest.iter().take(6).fold(String::new(), |mut s, b| {
            use std::fmt::Write as _;
            // Writing to a String cannot fail.
            let _infallible = write!(s, "{b:02x}");
            s
        });
        let base = self
            .root
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let name: String = base
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        format!("{}-{hex}", name.trim_start_matches('.'))
    }

    /// The commit the user's checkout is on.
    ///
    /// # Errors
    ///
    /// When git fails (for example, no commit yet).
    pub async fn head(&self) -> Result<String, Error> {
        self.git
            .line(&self.root, &["rev-parse", "--verify", "HEAD^{commit}"])
            .await
    }

    /// The branch the user's checkout is on, if any (`None` on a detached HEAD).
    pub async fn current_branch(&self) -> Option<String> {
        self.git
            .line(&self.root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .ok()
    }

    /// The commit `branch` is on; `None` when the repository has no such branch.
    pub async fn branch_head(&self, branch: &str) -> Option<String> {
        let full = format!("refs/heads/{branch}^{{commit}}");
        self.git
            .line(&self.root, &["rev-parse", "--verify", "--quiet", &full])
            .await
            .ok()
    }

    /// Whether `rev` is already in `at` (an ancestor of it; `HEAD` or a branch): a
    /// task's branch after it was merged. `false` when `rev` does not exist.
    ///
    /// # Errors
    ///
    /// When git cannot read `HEAD`.
    pub async fn contains(&self, at: &str, rev: &str) -> Result<bool, Error> {
        let commit = format!("{rev}^{{commit}}");
        if self
            .git
            .line(&self.root, &["rev-parse", "--verify", "--quiet", &commit])
            .await
            .is_err()
        {
            return Ok(false);
        }
        self.head().await?;
        // Exit 1 means "not an ancestor"; both revisions were checked above.
        Ok(self
            .git
            .run(&self.root, None, &["merge-base", "--is-ancestor", rev, at])
            .await
            .is_ok())
    }
}
