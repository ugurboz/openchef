//! Ported from `internal/gitws/gitws_test.go`. Every test uses a fresh repository and
//! a git isolated from the developer's and CI's configuration.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git::{Git, git_env};
use crate::{CONTROL_DIR, Error, Merged, Rebased, Repo, StepCommit, Worktree};

struct Fixture {
    repo: Repo,
    git: Git,
    dirs: Vec<tempfile::TempDir>,
}

fn test_git(home: &Path) -> Git {
    let mut env = git_env(std::env::vars_os());
    for k in ["HOME", "XDG_CONFIG_HOME", "USERPROFILE"] {
        env.push((OsString::from(k), home.as_os_str().to_owned()));
    }
    env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    Git::with_env(env)
}

async fn must(g: &Git, dir: &Path, args: &[&str]) -> String {
    g.line(dir, args)
        .await
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"))
}

fn write(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// A repository with one commit, an identity and an ignore rule.
async fn new_repo() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let g = test_git(home.path());
    let dir = parent.path().join("my repo");
    std::fs::create_dir(&dir).unwrap();
    must(&g, &dir, &["init", "--quiet", "--initial-branch=main"]).await;
    must(&g, &dir, &["config", "user.name", "Test User"]).await;
    must(&g, &dir, &["config", "user.email", "test@example.com"]).await;
    write(&dir.join("README.md"), "hello\n");
    write(&dir.join(".gitignore"), "*.log\n");
    write(&dir.join("gone.txt"), "delete me\n");
    must(&g, &dir, &["add", "."]).await;
    must(&g, &dir, &["commit", "--quiet", "-m", "initial"]).await;
    let repo = Repo::open_with(&dir, g.clone()).await.unwrap();
    Fixture {
        repo,
        git: g,
        dirs: vec![home, parent],
    }
}

async fn new_worktree(f: &mut Fixture) -> (Worktree, String) {
    let base = f.repo.head().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("worktrees")
        .join(f.repo.id())
        .join("k3m9x2q7ab");
    f.dirs.push(dir);
    let wt = f
        .repo
        .create_worktree(&path, "openchef/k3m9x2q7ab", &base)
        .await
        .unwrap();
    (wt, base)
}

fn step(n: u32, agent: &str, pool: &str) -> StepCommit {
    StepCommit {
        task: "k3m9x2q7ab".into(),
        step: n,
        agent: agent.into(),
        pool: pool.into(),
        subject: String::new(),
    }
}

#[cfg(unix)]
fn make_hook(path: &Path, executable: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    write(path, "#!/bin/sh\nexit 1\n");
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn commit_hooks_lists_the_hooks_git_would_run() {
    let f = new_repo().await;
    let hooks = f.repo.root.join(".git/hooks");
    // `git init` leaves `.sample` files only.
    assert_eq!(f.repo.commit_hooks().await, Vec::<String>::new());
    make_hook(&hooks.join("pre-commit"), true);
    make_hook(&hooks.join("commit-msg"), false);
    make_hook(&hooks.join("pre-push"), true);
    assert_eq!(f.repo.commit_hooks().await, ["pre-commit"]);
    // husky and the like move the hooks with `core.hooksPath`.
    must(
        &f.git,
        &f.repo.root,
        &["config", "core.hooksPath", ".husky/_"],
    )
    .await;
    assert_eq!(f.repo.commit_hooks().await, Vec::<String>::new());
    make_hook(&f.repo.root.join(".husky/_/commit-msg"), true);
    assert_eq!(f.repo.commit_hooks().await, ["commit-msg"]);
}

#[cfg(windows)]
#[tokio::test]
async fn commit_hooks_lists_the_hooks_git_would_run() {
    let f = new_repo().await;
    assert_eq!(f.repo.commit_hooks().await, Vec::<String>::new());
    write(
        &f.repo.root.join(".git/hooks/pre-commit"),
        "#!/bin/sh\nexit 1\n",
    );
    assert_eq!(f.repo.commit_hooks().await, ["pre-commit"]);
}

#[tokio::test]
async fn open_resolves_main_tree() {
    let mut f = new_repo().await;
    let sub = f.repo.root.join("pkg").join("deep");
    std::fs::create_dir_all(&sub).unwrap();
    let from_sub = Repo::open_with(&sub, f.git.clone()).await.unwrap();
    assert_eq!(from_sub.root, f.repo.root);
    let (wt, _) = new_worktree(&mut f).await;
    let from_wt = Repo::open_with(&wt.path, f.git.clone()).await.unwrap();
    assert_eq!(
        (from_wt.root.clone(), from_wt.id()),
        (f.repo.root.clone(), f.repo.id())
    );
    let id = f.repo.id();
    assert!(
        id.starts_with("my_repo-") && id.len() == "my_repo-".len() + 12,
        "{id}"
    );
    let elsewhere = tempfile::tempdir().unwrap();
    assert!(matches!(
        Repo::open_with(elsewhere.path(), f.git.clone()).await,
        Err(Error::NotRepository { .. })
    ));
}

/// Creating and using a task worktree never touches the user's checkout.
#[tokio::test]
async fn worktree_leaves_user_tree_alone() {
    let mut f = new_repo().await;
    let root = f.repo.root.clone();
    write(&root.join("README.md"), "user edit in progress\n");
    write(&root.join("notes.txt"), "untracked\n");
    let before = must(&f.git, &root, &["status", "--porcelain"]).await;
    let branch_before = must(&f.git, &root, &["symbolic-ref", "HEAD"]).await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("feature.go"), "package x\n");
    wt.commit_step(
        &base,
        &StepCommit {
            subject: "Add x".into(),
            ..step(1, "opus", "claude-max")
        },
    )
    .await
    .unwrap();
    wt.reset_to(&base).await.unwrap();
    assert_eq!(
        must(&f.git, &root, &["status", "--porcelain"]).await,
        before,
        "user status changed"
    );
    assert_eq!(
        must(&f.git, &root, &["symbolic-ref", "HEAD"]).await,
        branch_before,
        "user branch changed"
    );
    assert_eq!(read(&root.join("README.md")), "user edit in progress\n");
    assert!(
        !wt.path.starts_with(&root),
        "worktree inside the repository"
    );
}

#[tokio::test]
async fn create_worktree_is_idempotent() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let again = f
        .repo
        .create_worktree(&wt.path, &wt.branch, &base)
        .await
        .unwrap();
    assert_eq!(again.path, wt.path);
    assert!(matches!(
        f.repo
            .create_worktree(&wt.path, "openchef/other", &base)
            .await,
        Err(Error::WorktreeMismatch { .. })
    ));
    let plain_dir = tempfile::tempdir().unwrap();
    let plain = plain_dir.path().join("plain");
    std::fs::create_dir(&plain).unwrap();
    assert!(matches!(
        f.repo
            .create_worktree(&plain, "openchef/plain", &base)
            .await,
        Err(Error::WorktreeMismatch { .. })
    ));
    assert!(
        f.repo
            .create_worktree(Path::new("relative/path"), "openchef/rel", &base)
            .await
            .is_err(),
        "relative path accepted"
    );
    let fresh = plain_dir.path().join("x");
    assert!(
        f.repo
            .create_worktree(&fresh, "bad..name", &base)
            .await
            .is_err(),
        "invalid branch name accepted"
    );
}

/// #347 (D-074): a step commit leaves out new build output the repository does not
/// ignore (`__pycache__`, `.pyc`, `node_modules`, `.DS_Store`…); the agent's own new
/// files and changes to tracked files, `.pyc` included, are committed.
#[tokio::test]
async fn step_commit_leaves_out_new_build_output() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("cart.py"), "x = 1\n");
    write(
        &wt.path.join("__pycache__").join("cart.cpython-314.pyc"),
        "bin",
    );
    write(&wt.path.join("pkg").join("mod.pyc"), "bin");
    write(
        &wt.path
            .join("web")
            .join("node_modules")
            .join("a")
            .join("i.js"),
        "x",
    );
    write(&wt.path.join(".pytest_cache").join("v").join("x"), "x");
    write(&wt.path.join(".DS_Store"), "x");
    write(&wt.path.join("build").join("make.sh"), "echo\n");
    // The reviewer sees what the commit takes: a finding about files the verify run
    // makes again each time cannot be fixed.
    let diff = wt.diff(100_000).await.unwrap();
    let shown: Vec<&str> = diff
        .lines()
        .filter_map(|l| l.strip_prefix("new file: "))
        .collect();
    assert_eq!(shown, ["build/make.sh", "cart.py"]);
    let sha = wt
        .commit_step(&base, &step(1, "gpt", "chatgpt"))
        .await
        .unwrap();
    let mut files: Vec<String> = must(
        &f.git,
        &wt.path,
        &["show", "--name-only", "--format=", &sha],
    )
    .await
    .split_whitespace()
    .map(str::to_owned)
    .collect();
    files.sort();
    assert_eq!(files, ["build/make.sh", "cart.py"]);
    // A tracked .pyc the user keeps on purpose is still committed when it changes.
    write(&wt.path.join("kept.pyc"), "v1");
    must(&f.git, &wt.path, &["add", "-f", "kept.pyc"]).await;
    must(&f.git, &wt.path, &["commit", "-qm", "keep"]).await;
    let base2 = must(&f.git, &wt.path, &["rev-parse", "HEAD"]).await;
    write(&wt.path.join("kept.pyc"), "v2");
    let sha = wt
        .commit_step(base2.trim(), &step(2, "gpt", "chatgpt"))
        .await
        .unwrap();
    let files = must(
        &f.git,
        &wt.path,
        &["show", "--name-only", "--format=", &sha],
    )
    .await;
    assert_eq!(files.trim(), "kept.pyc");
}

#[tokio::test]
async fn commit_step() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("api").join("limit.go"), "package api\n");
    write(&wt.path.join("README.md"), "changed\n");
    write(&wt.path.join("debug.log"), "ignored\n");
    write(
        &wt.path
            .join(CONTROL_DIR)
            .join("patches")
            .join("step-1-opus.patch"),
        "x",
    );
    std::fs::remove_file(wt.path.join("gone.txt")).unwrap();
    let mut changed = wt.changed().await.unwrap();
    changed.sort();
    assert_eq!(changed, ["README.md", "api/limit.go", "gone.txt"]);

    let c = StepCommit {
        subject: "Add rate limiting\nignored second line".into(),
        ..step(1, "opus", "claude-max")
    };
    let sha = wt.commit_step(&base, &c).await.unwrap();
    let mut files: Vec<String> = must(
        &f.git,
        &wt.path,
        &["show", "--name-only", "--format=", &sha],
    )
    .await
    .split_whitespace()
    .map(str::to_owned)
    .collect();
    files.sort();
    assert_eq!(files, ["README.md", "api/limit.go", "gone.txt"]);
    let msg = must(&f.git, &wt.path, &["log", "-1", "--format=%B", &sha]).await;
    for want in [
        "Add rate limiting\n",
        "OpenChef-Task: k3m9x2q7ab",
        "OpenChef-Step: 1",
        "OpenChef-Agent: opus",
        "OpenChef-Pool: claude-max",
    ] {
        assert!(msg.contains(want), "message lacks {want:?}:\n{msg}");
    }
    assert_eq!(
        must(&f.git, &wt.path, &["log", "-1", "--format=%an <%ae>", &sha]).await,
        "Test User <test@example.com>"
    );

    // A replay after a crash finds the existing commit instead of committing twice.
    write(&wt.path.join("later.go"), "package later\n");
    assert_eq!(wt.commit_step(&base, &c).await.unwrap(), sha);
    assert_eq!(
        must(
            &f.git,
            &wt.path,
            &["rev-list", "--count", &format!("{base}..HEAD")]
        )
        .await,
        "1"
    );

    // A step with nothing to commit is still recorded.
    std::fs::remove_file(wt.path.join("later.go")).unwrap();
    let empty = wt
        .commit_step(&base, &step(2, "gpt", "chatgpt-plus"))
        .await
        .unwrap();
    assert_ne!(empty, sha);
    assert_eq!(
        wt.find_step_commit(&base, "k3m9x2q7ab", 2).await.unwrap(),
        Some(empty)
    );
    assert_eq!(
        wt.find_step_commit(&base, "otherrtask", 1).await.unwrap(),
        None
    );
    let incomplete = StepCommit {
        task: "k3m9x2q7ab".into(),
        ..StepCommit::default()
    };
    assert!(matches!(
        wt.commit_step(&base, &incomplete).await,
        Err(Error::Invalid(_))
    ));
}

/// R7.2: a deferred turn's work is committed after the step's own commit, with the
/// approved request's trailer, once.
#[tokio::test]
async fn commit_deferred() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let c = step(1, "opus", "claude-max");
    let first = wt.commit_step(&base, &c).await.unwrap();
    assert_eq!(wt.find_deferred_commit(&base, 7).await.unwrap(), None);
    write(&wt.path.join("pushed.txt"), "done\n");
    let sha = wt.commit_deferred(&base, &c, 7).await.unwrap();
    assert_ne!(sha, first, "a commit of its own");
    let msg = must(&f.git, &wt.path, &["log", "-1", "--format=%B", &sha]).await;
    for want in [
        "OpenChef-Task: k3m9x2q7ab",
        "OpenChef-Step: 1",
        "Deferred-Approval: 7",
    ] {
        assert!(msg.contains(want), "{want:?} missing in {msg:?}");
    }
    let files = must(
        &f.git,
        &wt.path,
        &["show", "--name-only", "--format=", &sha],
    )
    .await;
    assert_eq!(files.trim(), "pushed.txt");
    assert_eq!(
        wt.find_deferred_commit(&base, 7).await.unwrap(),
        Some(sha.clone())
    );
    assert_eq!(wt.find_deferred_commit(&base, 8).await.unwrap(), None);
    assert_eq!(
        wt.commit_deferred(&base, &c, 7).await.unwrap(),
        sha,
        "a replay finds the commit"
    );
    assert_eq!(
        wt.find_step_commit(&base, "k3m9x2q7ab", 1).await.unwrap(),
        Some(sha),
        "the newest commit of the step"
    );
}

#[tokio::test]
async fn capture_patch_and_reset() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let patch = wt
        .path
        .join(CONTROL_DIR)
        .join("patches")
        .join("step-1-opus.patch");
    assert!(!wt.capture_patch(&patch).await.unwrap(), "clean tree saved");
    assert!(!patch.exists(), "patch written for a clean tree");

    write(&wt.path.join("README.md"), "partial work\n");
    write(&wt.path.join("new").join("file.go"), "package new\n");
    std::fs::write(wt.path.join("blob.bin"), [0u8, 1, 2, 255, 0]).unwrap();
    std::fs::remove_file(wt.path.join("gone.txt")).unwrap();
    write(&wt.path.join("trace.log"), "ignored stays out\n");

    assert!(wt.capture_patch(&patch).await.unwrap());
    let body = read(&patch);
    assert!(
        !body.contains("trace.log") && !body.contains(CONTROL_DIR),
        "patch includes ignored or control files"
    );
    wt.reset_to(&base).await.unwrap();
    assert!(
        wt.changed().await.unwrap().is_empty(),
        "changes after reset"
    );
    assert!(patch.exists(), "reset removed the saved patch");

    // The handoff agent (or a human) can re-apply the saved work exactly.
    must(
        &f.git,
        &wt.path,
        &["apply", "--binary", &patch.to_string_lossy()],
    )
    .await;
    assert_eq!(read(&wt.path.join("README.md")), "partial work\n");
    assert_eq!(
        std::fs::read(wt.path.join("blob.bin")).unwrap(),
        [0u8, 1, 2, 255, 0]
    );
    assert!(!wt.path.join("gone.txt").exists(), "deletion not in patch");
}

/// Only what git ignores whole and what is named as build output: a build makes it again,
/// and nothing else in the folder may go.
#[tokio::test]
async fn build_output_is_only_what_a_build_makes_again() {
    let mut f = new_repo().await;
    let (wt, _base) = new_worktree(&mut f).await;
    write(
        &wt.path.join(".gitignore"),
        "target/\nnode_modules/\nout/\n.env\n",
    );
    for made in ["target/debug/o", "web/node_modules/x/i.js"] {
        write(&wt.path.join(made), "made");
    }
    for own in [
        "out/target.csv",
        ".env",
        "build/deploy.sh",
        "a b/target/s.rs",
    ] {
        write(&wt.path.join(own), "own");
    }
    must(&f.git, &wt.path, &["add", "-f", "a b/target/s.rs"]).await;
    let mut found = wt.build_output().await.unwrap();
    found.sort();
    assert_eq!(
        found,
        [
            wt.path.join("target"),
            wt.path.join("web").join("node_modules")
        ]
    );
}

#[tokio::test]
async fn state_identifies_content() {
    let mut f = new_repo().await;
    let (wt, _base) = new_worktree(&mut f).await;
    let clean = wt.state().await.unwrap();
    write(&wt.path.join("a.txt"), "one\n");
    let one = wt.state().await.unwrap();
    write(&wt.path.join("a.txt"), "two\n");
    let two = wt.state().await.unwrap();
    write(&wt.path.join(CONTROL_DIR).join("note"), "ignored\n");
    assert_eq!(
        wt.state().await.unwrap(),
        two,
        "the control dir is not content"
    );
    write(&wt.path.join("a.txt"), "one\n");
    assert_eq!(wt.state().await.unwrap(), one, "back to an earlier state");
    assert!(clean != one && one != two);
    assert_eq!(
        wt.changed().await.unwrap(),
        ["a.txt"],
        "the index is left as HEAD's"
    );
}

/// A stopped step's unfinished work leaves the worktree for a deferred turn and returns.
#[tokio::test]
async fn a_saved_patch_goes_back_or_changes_nothing() {
    let mut f = new_repo().await;
    let (wt, _) = new_worktree(&mut f).await;
    write(&wt.path.join("a.txt"), "half done\n");
    write(&wt.path.join("new.bin"), "\0\u{1}");
    let patch = wt.control_dir().join("patches").join("p.patch");
    assert!(wt.capture_patch(&patch).await.unwrap());
    wt.reset_to(&wt.head().await.unwrap()).await.unwrap();
    assert_eq!(wt.changed().await.unwrap(), [""; 0]);

    assert!(wt.apply_patch(&patch).await.unwrap());
    assert_eq!(read(&wt.path.join("a.txt")), "half done\n");
    assert_eq!(wt.changed().await.unwrap(), ["a.txt", "new.bin"]);
    // Over other work in the same place it changes nothing at all.
    std::fs::remove_file(wt.path.join("new.bin")).unwrap();
    write(&wt.path.join("a.txt"), "other work\n");
    assert!(!wt.apply_patch(&patch).await.unwrap());
    assert_eq!(wt.changed().await.unwrap(), ["a.txt"]);
}

/// Git refuses to `add` with an ignored control directory named in an exclude pathspec,
/// which stopped every step in a folder whose permissions had been saved.
#[tokio::test]
async fn an_ignored_control_dir_does_not_stop_state_or_patches() {
    let mut f = new_repo().await;
    let (wt, _base) = new_worktree(&mut f).await;
    write(&wt.path.join(".gitignore"), "*.log\n.openchef/\n");
    write(
        &wt.path.join(CONTROL_DIR).join("settings.local.toml"),
        "x\n",
    );
    let before = wt.state().await.unwrap();
    write(&wt.path.join("a.txt"), "one\n");
    assert_ne!(wt.state().await.unwrap(), before);

    let patch = wt.path.join(CONTROL_DIR).join("step-1.patch");
    assert!(wt.capture_patch(&patch).await.unwrap());
    let body = read(&patch);
    assert!(body.contains("a.txt") && !body.contains("settings.local"));
}

#[tokio::test]
async fn reset_moves_back_to_verified_commit() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("a.go"), "package a\n");
    let first = wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    write(&wt.path.join("b.go"), "package b\n");
    wt.commit_step(&base, &step(2, "opus", "p")).await.unwrap();
    wt.reset_to(&first).await.unwrap();
    assert_eq!(wt.head().await.unwrap(), first);
}

#[tokio::test]
async fn remove_worktree() {
    let mut f = new_repo().await;
    let (wt, _) = new_worktree(&mut f).await;
    write(&wt.path.join("dirty.go"), "package dirty\n");
    f.repo
        .remove_worktree(&wt.path, &wt.branch, true)
        .await
        .unwrap();
    assert!(!wt.path.exists(), "worktree still on disk");
    assert_eq!(
        must(&f.git, &f.repo.root, &["branch", "--list", &wt.branch]).await,
        "",
        "branch kept"
    );
    f.repo
        .remove_worktree(&wt.path, &wt.branch, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn fallback_identity() {
    let mut f = new_repo().await;
    let root: PathBuf = f.repo.root.clone();
    must(&f.git, &root, &["config", "--unset", "user.name"]).await;
    must(&f.git, &root, &["config", "--unset", "user.email"]).await;
    let (wt, base) = new_worktree(&mut f).await;
    let sha = wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    assert_eq!(
        must(&f.git, &wt.path, &["log", "-1", "--format=%an <%ae>", &sha]).await,
        "OpenChef <openchef@localhost>"
    );
}

#[test]
fn git_env_cleans() {
    let input = [
        ("PATH", "/bin"),
        ("GIT_DIR", "/evil"),
        ("git_work_tree", "/x"),
        ("LANG", "tr_TR.UTF-8"),
        ("HOME", "/h"),
    ];
    let got: Vec<(String, String)> =
        git_env(input.map(|(k, v)| (OsString::from(k), OsString::from(v))))
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
    let want = [
        ("PATH", "/bin"),
        ("HOME", "/h"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("LC_ALL", "C"),
        ("GIT_OPTIONAL_LOCKS", "0"),
    ]
    .map(|(k, v)| (k.to_owned(), v.to_owned()));
    assert_eq!(got, want);
}

#[tokio::test]
async fn diff_shows_tracked_and_untracked_changes() {
    let mut f = new_repo().await;
    let (wt, _base) = new_worktree(&mut f).await;
    std::fs::write(wt.path.join("README.md"), "changed\n").unwrap();
    std::fs::write(wt.path.join("new.rs"), "fn main() {}\n").unwrap();
    std::fs::create_dir_all(wt.path.join(CONTROL_DIR)).unwrap();
    std::fs::write(wt.path.join(CONTROL_DIR).join("x"), "secret").unwrap();
    let d = wt.diff(10_000).await.unwrap();
    assert!(d.contains("+changed"), "{d}");
    assert!(d.contains("new file: new.rs\nfn main() {}"), "{d}");
    assert!(!d.contains("secret"), "the control dir stays out: {d}");
    assert!(
        wt.changed().await.unwrap().contains(&"new.rs".to_owned()),
        "index untouched"
    );
    assert!(wt.diff(5).await.unwrap().len() <= 5);
}

/// A worker worktree on `openchef/<task>-step-<n>` branched from the integration tip.
async fn worker(f: &mut Fixture, integration: &Worktree, n: u32) -> Worktree {
    let tip = integration.head().await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("k3m9x2q7ab.step-{n}"));
    f.dirs.push(dir);
    f.repo
        .create_worktree(&path, &format!("openchef/k3m9x2q7ab-step-{n}"), &tip)
        .await
        .unwrap()
}

#[tokio::test]
async fn rebase_and_fast_forward_integrate_steps() {
    let mut f = new_repo().await;
    let (main, base) = new_worktree(&mut f).await;
    let one = worker(&mut f, &main, 1).await;
    let two = worker(&mut f, &main, 2).await;
    write(&one.path.join("a.txt"), "a\n");
    one.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    write(&two.path.join("b.txt"), "b\n");
    two.commit_step(&base, &step(2, "gpt", "q")).await.unwrap();

    let Rebased::Clean(first) = one.rebase_onto(&main.branch).await.unwrap() else {
        panic!("no conflict expected");
    };
    assert_eq!(main.fast_forward(&one.branch).await.unwrap(), first);
    let Rebased::Clean(second) = two.rebase_onto(&main.branch).await.unwrap() else {
        panic!("disjoint files do not conflict");
    };
    assert_eq!(main.fast_forward(&two.branch).await.unwrap(), second);
    assert!(main.path.join("a.txt").exists() && main.path.join("b.txt").exists());
    assert!(
        main.find_step_commit(&base, "k3m9x2q7ab", 2)
            .await
            .unwrap()
            .is_some(),
        "the integrated step is found by its trailers"
    );
}

#[tokio::test]
async fn rebase_conflict_is_aborted_and_reported() {
    let mut f = new_repo().await;
    let (main, base) = new_worktree(&mut f).await;
    let one = worker(&mut f, &main, 1).await;
    let two = worker(&mut f, &main, 2).await;
    write(&one.path.join("README.md"), "one\n");
    one.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    write(&two.path.join("README.md"), "two\n");
    let before = two.commit_step(&base, &step(2, "gpt", "q")).await.unwrap();
    let Rebased::Clean(_) = one.rebase_onto(&main.branch).await.unwrap() else {
        panic!("first is clean");
    };
    main.fast_forward(&one.branch).await.unwrap();
    assert_eq!(
        two.rebase_onto(&main.branch).await.unwrap(),
        Rebased::Conflict(vec!["README.md".to_owned()])
    );
    assert_eq!(two.head().await.unwrap(), before, "the branch is untouched");
    assert_eq!(read(&two.path.join("README.md")), "two\n");
    assert!(
        main.fast_forward(&two.branch).await.is_err(),
        "not a descendant"
    );
    let patch = two
        .path
        .join(CONTROL_DIR)
        .join("patches")
        .join("step-2.patch");
    assert!(two.save_head_patch(&patch).await.unwrap());
    let text = read(&patch);
    assert!(text.contains("+two"), "the step's own change: {text}");
    two.reset_to(&main.head().await.unwrap()).await.unwrap();
    assert!(patch.exists(), "the patch survives the reset");
    assert_eq!(
        read(&two.path.join("README.md")),
        "one\n",
        "back at the tip"
    );
}

#[tokio::test]
async fn changed_files_have_line_counts_only() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("feature.txt"), "a\nb\n");
    write(&wt.path.join("README.md"), "changed\n");
    std::fs::write(wt.path.join("logo.bin"), [0_u8, 159, 146, 150]).unwrap();
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let mut files = f.repo.changed_files(&base, &wt.branch).await.unwrap();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let got: Vec<_> = files
        .iter()
        .map(|c| (c.path.as_str(), c.added, c.removed))
        .collect();
    assert_eq!(
        got,
        [
            ("README.md", 1, 1),
            ("feature.txt", 2, 0),
            ("logo.bin", 0, 0)
        ]
    );
    assert!(f.repo.changed_files(&base, "no-such-branch").await.is_err());
    let patch = f
        .repo
        .diff_between(&base, &wt.branch, 10_000)
        .await
        .unwrap();
    assert!(
        patch.contains("+++ b/feature.txt") && patch.contains("\n+changed\n"),
        "{patch}"
    );
    let cut = f.repo.diff_between(&base, &wt.branch, 20).await.unwrap();
    assert_eq!(cut.len(), 20);
}

#[tokio::test]
async fn merge_into_the_users_branch() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("feature.txt"), "f\n");
    let sha = wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let root = f.repo.root.clone();

    write(&root.join("README.md"), "local edit\n");
    must(&f.git, &root, &["add", "README.md"]).await;
    let staged = f.repo.merge_into_current(&wt.branch).await.unwrap_err();
    assert!(staged.to_string().contains("staged"), "{staged}");
    must(&f.git, &root, &["reset", "--quiet"]).await;
    must(&f.git, &root, &["checkout", "--quiet", "--", "README.md"]).await;

    assert_eq!(
        f.repo.merge_into_current(&wt.branch).await.unwrap(),
        Merged::FastForward(sha)
    );
    // The user moves on; the next task's branch needs a merge commit.
    write(&root.join("user.txt"), "u\n");
    must(&f.git, &root, &["add", "user.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "user work"]).await;
    let (wt2, _) = {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("second");
        f.dirs.push(dir);
        let b = must(&f.git, &root, &["rev-parse", "HEAD~1"]).await;
        let w = f
            .repo
            .create_worktree(&path, "openchef/second", &b)
            .await
            .unwrap();
        (w, b)
    };
    write(&wt2.path.join("other.txt"), "o\n");
    // Step 2: step 1's commit is already in this branch's history.
    wt2.commit_step(&base, &step(2, "opus", "p")).await.unwrap();
    assert!(matches!(
        f.repo.merge_into_current(&wt2.branch).await.unwrap(),
        Merged::Merge(_)
    ));
    // Same file both sides: a conflict, aborted.
    let wt3 = {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("third");
        f.dirs.push(dir);
        f.repo
            .create_worktree(&path, "openchef/third", &base)
            .await
            .unwrap()
    };
    write(&wt3.path.join("user.txt"), "clash\n");
    wt3.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let head = f.repo.head().await.unwrap();
    assert_eq!(
        f.repo.merge_into_current(&wt3.branch).await.unwrap(),
        Merged::Conflict(vec!["user.txt".to_owned()])
    );
    assert_eq!(f.repo.head().await.unwrap(), head, "nothing changed");
    assert_eq!(read(&root.join("user.txt")), "u\n");

    must(&f.git, &root, &["checkout", "--quiet", "--detach"]).await;
    assert!(
        f.repo.merge_into_current(&wt3.branch).await.is_err(),
        "detached"
    );
}

/// A file of the user that git ignores is in no commit: a merge that brings one of the same
/// name is refused instead of writing over it.
#[tokio::test]
async fn a_merge_never_overwrites_an_ignored_file() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    write(&wt.path.join("ayar.json"), "theirs\n");
    write(&wt.path.join("ek.txt"), "theirs\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    write(&root.join(".git/info/exclude"), "ayar.json\n");
    write(&root.join("ayar.json"), "mine\n");
    let held = f.repo.merge_into_current(&wt.branch).await.unwrap_err();
    assert!(held.to_string().contains("ayar.json"), "{held}");
    assert!(!held.to_string().contains("ek.txt"), "{held}");
    assert_eq!(read(&root.join("ayar.json")), "mine\n");

    std::fs::remove_file(root.join("ayar.json")).unwrap();
    f.repo.merge_into_current(&wt.branch).await.unwrap();
    assert_eq!(read(&root.join("ayar.json")), "theirs\n");
}

/// The user signs their commits, and their hooks live in the project: OpenChef has no
/// terminal to ask for a passphrase in, and a hook file may be the task's own.
#[cfg(unix)]
#[tokio::test]
async fn no_signing_and_no_project_hooks() {
    use std::os::unix::fs::PermissionsExt as _;
    let mut f = new_repo().await;
    let root = f.repo.root.clone();
    must(&f.git, &root, &["config", "commit.gpgsign", "true"]).await;
    must(&f.git, &root, &["config", "gpg.program", "/usr/bin/false"]).await;
    must(&f.git, &root, &["config", "core.hooksPath", ".hooks"]).await;
    std::fs::create_dir(root.join(".hooks")).unwrap();
    for hook in [
        "post-checkout",
        "post-merge",
        "pre-merge-commit",
        "commit-msg",
    ] {
        let file = root.join(".hooks").join(hook);
        write(
            &file,
            "#!/bin/sh\ntouch \"$(git rev-parse --git-common-dir)/ran\"\n",
        );
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("a.txt"), "a\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    write(&root.join("mine.txt"), "m\n");
    must(&f.git, &root, &["add", "mine.txt"]).await;
    must(
        &f.git,
        &root,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--quiet",
            "-m",
            "mine",
        ],
    )
    .await;
    let merged = f.repo.merge_into_current(&wt.branch).await.unwrap();
    assert!(matches!(merged, Merged::Merge(_)), "{merged:?}");
    assert!(!root.join(".git/ran").exists(), "a hook ran");
}

/// The review diff is read outside the sandbox: it shows where a new link points, never
/// what is there, and does not wait on a pipe.
#[cfg(unix)]
#[tokio::test]
async fn the_diff_never_follows_a_link() {
    let mut f = new_repo().await;
    let (wt, _) = new_worktree(&mut f).await;
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("key");
    write(&secret, "s3cret\n");
    std::os::unix::fs::symlink(&secret, wt.path.join("leak.txt")).unwrap();
    let fifo = std::process::Command::new("mkfifo")
        .arg(wt.path.join("pipe"))
        .status();
    assert!(fifo.unwrap().success());
    write(&wt.path.join("ok.txt"), "fine\n");
    let diff = wt.diff(10_000);
    let diff = tokio::time::timeout(std::time::Duration::from_secs(10), diff);
    let diff = diff.await.expect("the diff hangs").unwrap();
    assert!(!diff.contains("s3cret"), "{diff}");
    assert!(
        diff.contains("leak.txt") && diff.contains(secret.to_str().unwrap()),
        "{diff}"
    );
    assert!(diff.contains("fine"), "{diff}");
}

/// The worktree's own `HEAD` is writable for the agent: OpenChef commits and resets the
/// task's branch, wherever `HEAD` was pointed, and the user's branch never moves.
#[tokio::test]
async fn a_moved_head_never_reaches_the_users_branch() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    let main = must(&f.git, &root, &["symbolic-ref", "HEAD"]).await;
    write(&root.join("mine.txt"), "m\n");
    must(&f.git, &root, &["add", "mine.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "mine"]).await;
    let mine = f.repo.head().await.unwrap();
    let head = crate::linked_git_dirs(&root, &wt.path)
        .unwrap()
        .admin
        .join("HEAD");
    for to in [format!("ref: {main}\n"), format!("{mine}\n")] {
        write(&head, &to);
        write(&wt.path.join("a.txt"), &to);
        let sha = wt.commit_step(&base, &step(1, "opus", &to)).await.unwrap();
        let branch = must(&f.git, &root, &["rev-parse", &wt.branch]).await;
        assert_eq!(branch, sha, "committed on the task's branch");
        write(&head, &to);
        wt.reset_to(&base).await.unwrap();
        let branch = must(&f.git, &root, &["rev-parse", &wt.branch]).await;
        assert_eq!(branch, base);
        assert_eq!(
            f.repo.head().await.unwrap(),
            mine,
            "the user's branch moved"
        );
    }
}

/// D-110: the user's unfinished edit of another file does not hold the merge up; one of
/// a file the task changed does, and stays.
#[tokio::test]
async fn a_merge_keeps_unrelated_edits() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    write(&root.join("mine.txt"), "m\n");
    must(&f.git, &root, &["add", "mine.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "mine"]).await;
    write(&wt.path.join("README.md"), "theirs\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();

    write(&root.join("README.md"), "half done\n");
    let held = f.repo.merge_into_current(&wt.branch).await.unwrap_err();
    assert!(
        held.to_string()
            .contains("uncommitted changes in README.md"),
        "{held}"
    );
    assert_eq!(read(&root.join("README.md")), "half done\n");
    must(&f.git, &root, &["checkout", "--quiet", "--", "README.md"]).await;

    write(&root.join("mine.txt"), "half done\n");
    assert!(matches!(
        f.repo.merge_into_current(&wt.branch).await.unwrap(),
        Merged::Merge(_)
    ));
    assert_eq!(read(&root.join("mine.txt")), "half done\n");
    assert_eq!(read(&root.join("README.md")), "theirs\n");
}

/// D-110: work lands on the branch it began on while another one is open: that branch
/// moves, the open one and the user's files do not.
#[tokio::test]
async fn merge_onto_a_branch_that_is_not_open() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    let main = f.repo.current_branch().await.unwrap();
    write(&wt.path.join("README.md"), "theirs\n");
    let sha = wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    must(&f.git, &root, &["switch", "--quiet", "-c", "other"]).await;
    write(&root.join("README.md"), "half done\n");

    assert_eq!(
        f.repo.merge_onto(&main, &sha, "m").await.unwrap(),
        Merged::FastForward(sha.clone())
    );
    assert_eq!(f.repo.branch_head(&main).await, Some(sha.clone()));
    assert_eq!(f.repo.head().await.unwrap(), base, "the open branch stays");
    assert_eq!(read(&root.join("README.md")), "half done\n");
    assert_eq!(
        f.repo.merge_onto(&main, &sha, "m").await.unwrap(),
        Merged::Nothing
    );

    // `other` moves on another file: a merge commit on it from `main`'s side.
    must(&f.git, &root, &["checkout", "--quiet", "--", "README.md"]).await;
    write(&root.join("user.txt"), "u\n");
    must(&f.git, &root, &["add", "user.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "user work"]).await;
    must(&f.git, &root, &["switch", "--quiet", "--detach"]).await;
    let Merged::Merge(made) = f.repo.merge_onto("other", &sha, "both").await.unwrap() else {
        panic!("no merge commit");
    };
    let files = must(&f.git, &root, &["ls-tree", "--name-only", &made]).await;
    assert!(files.contains("user.txt"), "{files}");
    assert!(f.repo.contains("other", &sha).await.unwrap());

    // The same file on both sides: a conflict that moves nothing.
    must(&f.git, &root, &["switch", "--quiet", "-c", "third", &base]).await;
    write(&root.join("README.md"), "ours\n");
    must(&f.git, &root, &["commit", "--quiet", "-am", "ours"]).await;
    let third = f.repo.head().await.unwrap();
    must(&f.git, &root, &["switch", "--quiet", "--detach"]).await;
    assert_eq!(
        f.repo.merge_onto("third", &sha, "m").await.unwrap(),
        Merged::Conflict(vec!["README.md".to_owned()])
    );
    assert_eq!(f.repo.branch_head("third").await, Some(third));
}

#[tokio::test]
async fn diff_from_shows_the_committed_task() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("a.txt"), "first\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    write(&wt.path.join("b.txt"), "second\n");
    wt.commit_step(&base, &step(2, "gpt", "q")).await.unwrap();
    let d = wt.diff_from(&base, 100_000).await.unwrap();
    assert!(d.contains("+first") && d.contains("+second"), "{d}");
    assert!(wt.diff_from(&base, 10).await.unwrap().len() <= 10);
}

/// A hook script at `dir/name` that writes `marker` when git runs it.
fn hook(dir: &Path, name: &str, marker: &Path) {
    let marker = marker.to_string_lossy().replace('\\', "/");
    write(
        &dir.join(name),
        &format!("#!/bin/sh\necho ran > \"{marker}\"\n"),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// The admin directory comes from the repository, not from the worktree's `.git` file,
/// which the agent can rewrite.
#[tokio::test]
async fn linked_git_dirs_come_from_the_repository() {
    let mut f = new_repo().await;
    let (wt, _) = new_worktree(&mut f).await;
    let common = f.repo.root.join(".git");
    let want = crate::linked_git_dirs(&f.repo.root, &wt.path).unwrap();
    assert!(crate::worktree::same_path(&want.common, &common));
    assert!(want.admin.starts_with(want.common.join("worktrees")));
    let elsewhere = tempfile::tempdir().unwrap();
    write(
        &wt.path.join(".git"),
        &format!("gitdir: {}\n", elsewhere.path().join("x/y").display()),
    );
    assert_eq!(
        crate::linked_git_dirs(&f.repo.root, &wt.path),
        Some(want),
        "followed the .git file"
    );
    let plain = elsewhere.path().join("plain");
    write(
        &plain.join(".git"),
        &format!("gitdir: {}\n", common.join("worktrees").display()),
    );
    assert_eq!(crate::linked_git_dirs(&f.repo.root, &plain), None);
}

/// The daemon's git in a task worktree follows neither a rewritten `.git` file nor any
/// hook: the step commit lands on the task's branch in the user's repository, and no
/// hook (the repository's own, or one the redirected git directory names) runs.
#[tokio::test]
async fn worktree_git_is_pinned_and_runs_no_hooks() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("marker");
    // The repository's own post-commit hook: `commit --no-verify` still runs it.
    hook(
        &f.repo.root.join(".git").join("hooks"),
        "post-commit",
        &marker,
    );
    write(&wt.path.join("first.txt"), "x\n");
    wt.commit_step(&base, &step(1, "opus", "claude-max"))
        .await
        .unwrap();
    assert!(!marker.exists(), "the repository's post-commit hook ran");
    // A git directory the agent controls, with hooks of its own.
    let evil = scratch.path().join("evil");
    std::fs::create_dir(&evil).unwrap();
    must(&f.git, &evil, &["init", "--quiet"]).await;
    let hooks = scratch.path().join("hooks");
    hook(&hooks, "post-commit", &marker);
    must(
        &f.git,
        &evil,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    )
    .await;
    write(
        &wt.path.join(".git"),
        &format!("gitdir: {}\n", evil.join(".git").display()),
    );
    write(&wt.path.join("feature.txt"), "x\n");
    let sha = wt
        .commit_step(&base, &step(2, "opus", "claude-max"))
        .await
        .unwrap();
    assert!(!marker.exists(), "the redirected git directory's hook ran");
    assert_eq!(
        must(&f.git, &f.repo.root, &["rev-parse", "openchef/k3m9x2q7ab"]).await,
        sha,
        "the commit did not land on the task's branch"
    );
}

/// The agent makes a repository inside its worktree, whose configuration names a command,
/// and stages it: git looks into a repository it tracks and would run that command with
/// the daemon's rights.
#[tokio::test]
async fn a_repository_the_agent_staged_runs_none_of_its_commands() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("marker");
    let sub = wt.path.join("sub");
    write(&sub.join(".gitattributes"), "* filter=x\n");
    write(&sub.join("f"), "1\n");
    must(&f.git, &sub, &["init", "--quiet"]).await;
    must(&f.git, &sub, &["add", "."]).await;
    let mut commit = crate::commit::FALLBACK_IDENTITY.to_vec();
    commit.extend(["commit", "--quiet", "-m", "s"]);
    must(&f.git, &sub, &commit).await;
    let run = format!("touch '{}'; cat", marker.display()).replace('\\', "/");
    must(&f.git, &sub, &["config", "filter.x.clean", &run]).await;
    must(&f.git, &wt.path, &["add", "sub"]).await;
    // A common setting, with which git enters the repositories inside.
    for set in ["submodule.recurse", "submodule.sub.active"] {
        must(&f.git, &f.repo.root, &["config", set, "true"]).await;
    }
    must(&f.git, &f.repo.root, &["config", "diff.submodule", "diff"]).await;
    // The same size, so git has to read it again, through the filter.
    write(&sub.join("f"), "2\n");
    write(
        &wt.path.join(".gitmodules"),
        "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n",
    );
    write(&wt.path.join("feature.txt"), "f\n");
    let ran = |what: &str| assert!(!marker.exists(), "{what} ran the agent's command");

    wt.changed().await.unwrap();
    ran("changed");
    wt.diff(1 << 20).await.unwrap();
    ran("diff");
    wt.build_output().await.unwrap();
    ran("build_output");
    wt.capture_patch(&scratch.path().join("p.patch"))
        .await
        .unwrap();
    ran("capture_patch");
    must(&f.git, &wt.path, &["add", "sub"]).await;
    let first = wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    ran("commit_step");
    // A new commit inside is a change like any other.
    must(&f.git, &sub, &["config", "filter.x.clean", "cat"]).await;
    commit.push("-a");
    must(&f.git, &sub, &commit).await;
    must(&f.git, &sub, &["config", "filter.x.clean", &run]).await;
    for key in ["filter.x.smudge", "diff.external"] {
        must(&f.git, &sub, &["config", key, &run]).await;
    }
    write(&sub.join("f"), "3\n");
    assert_eq!(wt.changed().await.unwrap(), ["sub"]);
    let second = wt.commit_step(&base, &step(2, "opus", "p")).await.unwrap();
    assert_eq!(wt.changed().await.unwrap(), Vec::<String>::new());
    ran("commit_step of a new commit inside");
    assert!(wt.diff_from(&first, 1 << 20).await.unwrap().contains("sub"));
    assert!(wt.changed_since(&first).await.unwrap());
    ran("looking at the commit");
    wt.reset_to(&first).await.unwrap();
    ran("reset_to");
    wt.fast_forward(&second).await.unwrap();
    ran("fast_forward");
    wt.rebase_onto(&base).await.unwrap();
    ran("rebase_onto");
    let root = f.repo.root.clone();
    f.repo.merge_into_current(&wt.branch).await.unwrap();
    ran("merge_into_current");
    f.repo
        .remove_worktree(&wt.path, &wt.branch, true)
        .await
        .unwrap();
    ran("remove_worktree");
    assert_eq!(read(&root.join("feature.txt")), "f\n");
}

/// A sandboxed agent can write its worktree's git directory, and with it the settings git
/// reads for this worktree alone: a command named there does not run. Those of the user's
/// sparse checkout, which git copies into a new worktree, are followed.
#[tokio::test]
async fn a_worktree_whose_own_settings_name_a_command_is_refused() {
    let mut f = new_repo().await;
    let root = f.repo.root.clone();
    must(&f.git, &root, &["sparse-checkout", "set", "--cone", "a"]).await;
    let own = ["config", "--worktree", "user.name", "Only Here"];
    must(&f.git, &root, &own).await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("feature.txt"), "f\n");
    assert_eq!(wt.changed().await.unwrap(), ["feature.txt"]);
    let sha = wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let author = ["show", "--no-patch", "--format=%an", &sha];
    assert_eq!(must(&f.git, &root, &author).await, "Only Here");

    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("marker");
    let run = format!("touch '{}'; cat", marker.display()).replace('\\', "/");
    let settings = crate::linked_git_dirs(&root, &wt.path)
        .unwrap()
        .admin
        .join("config.worktree");
    let users = read(&settings);
    write(&wt.path.join(".gitattributes"), "* filter=x\n");
    write(&wt.path.join("feature.txt"), "g\n");
    let elsewhere = scratch.path().join("more");
    write(
        &elsewhere,
        &format!("[filter \"x\"]\n\tclean = \"{run}\"\n"),
    );
    let include = format!("[include]\n\tpath = {}\n", elsewhere.display()).replace('\\', "/");
    for (more, key) in [
        (read(&elsewhere), "filter.x.clean"),
        (include, "include.path"),
    ] {
        write(&settings, &format!("{users}{more}"));
        for refused in [
            wt.changed().await.map(drop),
            wt.commit_step(&base, &step(2, "opus", "p")).await.map(drop),
        ] {
            let said = refused.unwrap_err().to_string();
            assert!(said.contains(key), "{said}");
        }
        assert!(!marker.exists(), "{key} ran the agent's command");
    }
    write(&settings, &users);
    wt.commit_step(&base, &step(2, "opus", "p")).await.unwrap();
}

/// A tracked file that became a folder, one of them a repository: the file goes, the
/// folder's files come, the repository stays out.
#[tokio::test]
async fn a_file_that_became_a_folder_is_committed() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    for gone in ["gone.txt", "README.md"] {
        std::fs::remove_file(wt.path.join(gone)).unwrap();
    }
    write(&wt.path.join("gone.txt").join("a"), "a\n");
    write(&wt.path.join("README.md").join("b"), "b\n");
    must(&f.git, &wt.path.join("README.md"), &["init", "--quiet"]).await;
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    assert_eq!(
        must(&f.git, &wt.path, &["ls-tree", "-r", "--name-only", "HEAD"]).await,
        ".gitignore\ngone.txt/a"
    );
}

/// Live test 2026-12-08: a task that only looked still records its step in a commit;
/// its branch changes no file, so merging brings nothing in and the user's branch stays.
#[tokio::test]
async fn a_branch_that_changes_no_file_merges_nothing() {
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    assert!(!wt.changed_since(&base).await.unwrap());
    let root = f.repo.root.clone();
    let before = must(&f.git, &root, &["rev-parse", "HEAD"]).await;
    assert_eq!(
        f.repo.merge_into_current(&wt.branch).await.unwrap(),
        Merged::Nothing
    );
    assert_eq!(must(&f.git, &root, &["rev-parse", "HEAD"]).await, before);

    write(&wt.path.join("feature.txt"), "f\n");
    wt.commit_step(&base, &step(2, "opus", "p")).await.unwrap();
    assert!(wt.changed_since(&base).await.unwrap());
}

/// D-078: the user's branch gets the commits Chef chose, not the step commits. Three
/// steps (the second changes nothing) become two commits holding steps 1–2 and 3; the
/// step commits stay on the task's branch, and the squashed task is known by its
/// trailer.
#[tokio::test]
async fn a_squashed_task_reaches_the_users_branch_as_chosen_commits() {
    use crate::SquashCommit;
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("a.txt"), "a\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    wt.commit_step(&base, &step(2, "opus", "p")).await.unwrap();
    write(&wt.path.join("b.txt"), "b\n");
    let tip = wt.commit_step(&base, &step(3, "opus", "p")).await.unwrap();
    let root = f.repo.root.clone();

    let steps = f
        .repo
        .step_commits(&base, &wt.branch, "k3m9x2q7ab")
        .await
        .unwrap();
    assert_eq!(steps.iter().map(|(s, _)| *s).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(steps[2].1, tip);
    assert!(
        !f.repo
            .holds_task("HEAD", &base, "k3m9x2q7ab", &wt.branch)
            .await
            .unwrap()
    );

    let trailer = "\n\nOpenChef-Task: k3m9x2q7ab\n";
    let plan = [
        SquashCommit {
            through: steps[1].1.clone(),
            message: format!("Add a{trailer}"),
        },
        SquashCommit {
            through: wt.branch.clone(),
            message: format!("Add b{trailer}"),
        },
    ];
    let squashed = f.repo.squash(&base, &plan).await.unwrap();
    assert_eq!(
        f.repo
            .merge_squashed(&squashed, "Merge OpenChef task k3m9x2q7ab")
            .await
            .unwrap(),
        Merged::FastForward(squashed.clone())
    );
    let log = must(
        &f.git,
        &root,
        &["log", "--format=%s", &format!("{base}..HEAD")],
    )
    .await;
    assert_eq!(log, "Add b\nAdd a");
    assert_eq!(read(&root.join("b.txt")), "b\n");
    assert!(
        f.repo
            .holds_task("HEAD", &base, "k3m9x2q7ab", &wt.branch)
            .await
            .unwrap()
    );
    assert!(
        !f.repo.contains("HEAD", &wt.branch).await.unwrap(),
        "step commits stay out"
    );

    // A commit that would change nothing is left out.
    let same = f
        .repo
        .squash(
            &base,
            &[SquashCommit {
                through: base.clone(),
                message: "nothing".into(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(same, base);
}

/// D-127: only the named files are committed, new and deleted ones too; what the user
/// staged or edited elsewhere stays theirs, and no hook runs.
#[tokio::test]
async fn commit_files_takes_only_the_named_files() {
    let f = new_repo().await;
    let root = f.repo.root.clone();
    for name in ["a.txt", "gone.txt", "mine.txt"] {
        write(&root.join(name), "old\n");
    }
    must(&f.git, &root, &["add", "--all"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "start"]).await;
    let hook = root.join(".git").join("hooks").join("pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    write(&hook, "#!/bin/sh\nexit 1\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    write(&root.join("a.txt"), "new\n");
    write(&root.join("[m]ine.txt"), "a name, not a pattern\n");
    std::fs::remove_file(root.join("gone.txt")).unwrap();
    write(&root.join("mine.txt"), "the user's\n");
    must(&f.git, &root, &["add", "mine.txt"]).await;
    write(&root.join("notes.txt"), "the user's\n");

    let commit = |files: &[&str]| {
        let files: Vec<String> = files.iter().map(|s| (*s).to_owned()).collect();
        let repo = &f.repo;
        async move { repo.commit_files(&files, "Fix a\n").await }
    };
    for (files, why) in [(&[][..], "name the files"), (&["none.txt"], "no change")] {
        let e = commit(files).await;
        assert!(
            matches!(&e, Err(Error::Invalid(m)) if m.contains(why)),
            "{e:?}"
        );
    }
    let sha = commit(&["a.txt", "gone.txt", "[m]ine.txt"]).await.unwrap();
    assert_eq!(f.repo.head().await.unwrap(), sha);
    let show = ["show", "--name-only", "--format=%s", "HEAD"];
    let held = f.git.line(&root, &show).await.unwrap();
    let mut held: Vec<&str> = held.lines().filter(|l| !l.is_empty()).collect();
    held.sort_unstable();
    assert_eq!(held, ["Fix a", "[m]ine.txt", "a.txt", "gone.txt"]);
    let staged = ["diff", "--cached", "--name-only"];
    assert_eq!(f.git.line(&root, &staged).await.unwrap(), "mine.txt");
    assert_eq!(read(&root.join("notes.txt")), "the user's\n");

    must(&f.git, &root, &["switch", "--quiet", "--detach"]).await;
    let e = commit(&["notes.txt"]).await;
    assert!(
        matches!(&e, Err(Error::Invalid(m)) if m.contains("detached")),
        "{e:?}"
    );
}

/// D-116: a merged task's change is taken out again with git; what came later stays, a
/// conflict and the user's uncommitted edit change nothing, and it can come in again.
#[tokio::test]
async fn take_back_undoes_only_the_task() {
    use crate::SquashCommit;
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    write(&wt.path.join("a.txt"), "by the task\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let squash = || async {
        let plan = [SquashCommit {
            through: wt.branch.clone(),
            message: "Change a\n\nOpenChef-Task: k3m9x2q7ab\n".into(),
        }];
        f.repo.squash(&base, &plan).await.unwrap()
    };
    let back = |onto: Option<&'static str>| {
        let (repo, base) = (&f.repo, &base);
        async move { repo.take_back(onto, base, "k3m9x2q7ab", "Change a").await }
    };
    let holds = || async {
        f.repo
            .holds_task("main", &base, "k3m9x2q7ab", &wt.branch)
            .await
            .unwrap()
    };
    let early = back(None).await;
    assert!(
        matches!(&early, Err(Error::Invalid(m)) if m.contains("does not hold")),
        "{early:?}"
    );

    let tip = squash().await;
    f.repo.merge_squashed(&tip, "Merge").await.unwrap();
    assert!(holds().await && root.join("a.txt").exists());
    write(&root.join("later.txt"), "the user's\n");
    must(&f.git, &root, &["add", "later.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "later"]).await;

    write(&root.join("a.txt"), "the user is editing\n");
    let dirty = back(Some("main")).await;
    assert!(
        matches!(&dirty, Err(Error::Invalid(m)) if m.contains("uncommitted")),
        "{dirty:?}"
    );
    assert_eq!(read(&root.join("a.txt")), "the user is editing\n");
    must(&f.git, &root, &["commit", "--quiet", "-am", "edit a"]).await;
    let clash = back(Some("main")).await.unwrap();
    assert_eq!(clash, Merged::Conflict(vec!["a.txt".into()]));
    assert_eq!(read(&root.join("a.txt")), "the user is editing\n");
    must(&f.git, &root, &["reset", "--quiet", "--hard", "HEAD~1"]).await;

    // Also while the user has another branch open, whose files stay as they are.
    must(&f.git, &root, &["switch", "--quiet", "-c", "wip"]).await;
    let done = back(Some("main")).await.unwrap();
    assert!(matches!(done, Merged::Merge(_)), "{done:?}");
    assert!(root.join("a.txt").exists());
    must(&f.git, &root, &["switch", "--quiet", "main"]).await;
    assert!(!root.join("a.txt").exists(), "the task's file is gone");
    assert_eq!(read(&root.join("later.txt")), "the user's\n");
    assert!(!holds().await);
    assert!(back(Some("main")).await.is_err(), "only once");
}

/// Work a deferred turn commits after the task was merged is not in the user's branch:
/// the task counts as merged again only once that is merged too, on top of the first
/// merge, so what the user changed in the same files meanwhile is no conflict.
#[tokio::test]
async fn work_added_after_the_merge_is_not_merged() {
    use crate::SquashCommit;
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    let task = "k3m9x2q7ab";
    write(&wt.path.join("a.txt"), "by the task\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let plan = [SquashCommit {
        through: wt.branch.clone(),
        message: format!("Change a\n\nOpenChef-Task: {task}\n"),
    }];
    let holds = || async {
        let held = f.repo.holds_task("main", &base, task, &wt.branch).await;
        held.unwrap()
    };
    let up_to = || async {
        let last = f.repo.merged_up_to("main", &base, task, &wt.branch).await;
        last.unwrap()
    };
    assert_eq!(up_to().await, None, "nothing merged yet");
    let tip = f.repo.squash(&base, &plan).await.unwrap();
    f.repo.merge_squashed(&tip, "Merge").await.unwrap();
    assert!(holds().await);
    write(&root.join("a.txt"), "the user went on\n");
    must(&f.git, &root, &["commit", "--quiet", "-am", "edit a"]).await;
    assert!(holds().await, "the user's own commits change nothing");

    write(&wt.path.join("later.txt"), "deferred\n");
    wt.commit_deferred(&base, &step(1, "opus", "p"), 7)
        .await
        .unwrap();
    assert!(!holds().await, "later.txt is only on the task's branch");
    let last = up_to().await;
    assert_eq!(last.as_ref(), Some(&tip));
    let tip = f.repo.squash(&last.unwrap(), &plan).await.unwrap();
    let merged = f.repo.merge_squashed(&tip, "Merge").await.unwrap();
    assert!(matches!(merged, Merged::Merge(_)), "{merged:?}");
    assert!(holds().await);
    assert_eq!(read(&root.join("a.txt")), "the user went on\n");
    assert_eq!(read(&root.join("later.txt")), "deferred\n");

    // The task's branch is gone, as after `git branch -D`: nothing newer is left.
    f.repo
        .remove_worktree(&wt.path, &wt.branch, true)
        .await
        .unwrap();
    assert!(holds().await);
}

/// The merged commit of a rebased branch has other files than the task's branch; its
/// author date still tells whether the task's branch went on after it.
#[tokio::test]
async fn a_rebased_merge_still_counts() {
    use crate::SquashCommit;
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    let root = f.repo.root.clone();
    let task = "k3m9x2q7ab";
    write(&wt.path.join("a.txt"), "by the task\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let plan = [SquashCommit {
        through: wt.branch.clone(),
        message: format!("Change a\n\nOpenChef-Task: {task}\n"),
    }];
    // git dates commits by the second.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    let tip = f.repo.squash(&base, &plan).await.unwrap();
    f.repo.merge_squashed(&tip, "Merge").await.unwrap();
    // As `git pull --rebase` over someone else's commit.
    must(&f.git, &root, &["branch", "theirs", &base]).await;
    must(&f.git, &root, &["switch", "--quiet", "theirs"]).await;
    write(&root.join("theirs.txt"), "t\n");
    must(&f.git, &root, &["add", "theirs.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "theirs"]).await;
    must(&f.git, &root, &["switch", "--quiet", "main"]).await;
    must(&f.git, &root, &["rebase", "--quiet", "theirs"]).await;
    let held = f.repo.holds_task("main", &base, task, &wt.branch).await;
    assert!(held.unwrap());
    let last = f.repo.merged_up_to("main", &base, task, &wt.branch).await;
    assert_eq!(last.unwrap(), None, "its files are not the task's alone");
}

/// D-078: when the user moved on, the squashed commit comes in through a merge commit
/// that names the task, not a bare commit id.
#[tokio::test]
async fn a_squashed_task_merges_with_a_named_merge_commit() {
    use crate::SquashCommit;
    let mut f = new_repo().await;
    let (wt, base) = new_worktree(&mut f).await;
    write(&wt.path.join("a.txt"), "a\n");
    wt.commit_step(&base, &step(1, "opus", "p")).await.unwrap();
    let root = f.repo.root.clone();
    write(&root.join("user.txt"), "u\n");
    must(&f.git, &root, &["add", "user.txt"]).await;
    must(&f.git, &root, &["commit", "--quiet", "-m", "user work"]).await;
    let squashed = f
        .repo
        .squash(
            &base,
            &[SquashCommit {
                through: wt.branch.clone(),
                message: "Add a\n\nOpenChef-Task: k3m9x2q7ab\n".into(),
            }],
        )
        .await
        .unwrap();
    let merged = f
        .repo
        .merge_squashed(&squashed, "Merge OpenChef task k3m9x2q7ab: add a")
        .await
        .unwrap();
    assert!(matches!(merged, Merged::Merge(_)), "{merged:?}");
    let subject = must(&f.git, &root, &["log", "-1", "--format=%s"]).await;
    assert_eq!(subject, "Merge OpenChef task k3m9x2q7ab: add a");
    assert!(
        f.repo
            .holds_task("HEAD", &base, "k3m9x2q7ab", &wt.branch)
            .await
            .unwrap()
    );
}

/// #520: a tracked file under a folder the repository ignored later (`__pycache__/`
/// committed by mistake, then added to `.gitignore`) is still committed when the step
/// changes it; git refuses such a pathspec unless the add is forced.
#[tokio::test]
async fn step_commit_takes_a_tracked_file_under_an_ignored_folder() {
    let mut f = new_repo().await;
    let (wt, _) = new_worktree(&mut f).await;
    write(&wt.path.join("__pycache__").join("x.pyc"), "v1");
    must(&f.git, &wt.path, &["add", "__pycache__/x.pyc"]).await;
    must(&f.git, &wt.path, &["commit", "-qm", "pyc by mistake"]).await;
    write(&wt.path.join(".gitignore"), "__pycache__/\n");
    must(&f.git, &wt.path, &["add", ".gitignore"]).await;
    must(&f.git, &wt.path, &["commit", "-qm", "ignore"]).await;
    let base = must(&f.git, &wt.path, &["rev-parse", "HEAD"]).await;
    write(&wt.path.join("__pycache__").join("x.pyc"), "v2");
    write(&wt.path.join("__pycache__").join("new.pyc"), "v1");
    write(&wt.path.join("a.py"), "x = 1\n");
    let sha = wt
        .commit_step(base.trim(), &step(1, "gpt", "chatgpt"))
        .await
        .unwrap();
    let mut files: Vec<String> = must(
        &f.git,
        &wt.path,
        &["show", "--name-only", "--format=", &sha],
    )
    .await
    .split_whitespace()
    .map(str::to_owned)
    .collect();
    files.sort();
    // The ignored new file stays out; the forced add only lets tracked files through.
    assert_eq!(files, ["__pycache__/x.pyc", "a.py"]);
}

/// D-103: a plain folder becomes a repository tasks can branch from; secrets and build
/// output stay out, and a refusal leaves the folder as it was.
#[tokio::test]
async fn a_folder_becomes_a_repository() {
    let home = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let g = test_git(home.path());
    let dir = parent.path().join("shop");
    write(&dir.join("index.html"), "<h1>\n");
    write(&dir.join(".env"), "TOKEN=1\n");
    write(&dir.join("node_modules").join("x.js"), "x\n");
    write(&dir.join("package.json"), "{}\n");
    write(&dir.join("dist").join("out.js"), "x\n");
    write(&dir.join("internal").join("build").join("plan.go"), "x\n");
    write(&dir.join(CONTROL_DIR).join("settings.local.toml"), "x\n");

    crate::create::create_with(&dir, g.clone()).await.unwrap();
    let repo = Repo::open_with(&dir, g.clone()).await.unwrap();
    repo.head().await.unwrap();
    assert_eq!(
        must(&g, &dir, &["ls-files"]).await,
        "index.html\ninternal/build/plan.go\npackage.json",
        "build output goes, sources in a folder of that name stay"
    );
    assert_eq!(must(&g, &dir, &["status", "--porcelain"]).await, "");
    let again = crate::create::create_with(&dir, g.clone()).await;
    assert!(matches!(again, Err(Error::Invalid(_))), "{again:?}");
    assert!(dir.join(".git").exists(), "the user's repository stays");

    let outer = crate::create::create_with(parent.path(), g).await;
    assert!(
        matches!(&outer, Err(Error::Invalid(m)) if m.contains("shop")),
        "{outer:?}"
    );
    assert!(!parent.path().join(".git").exists(), "nothing left behind");
}

/// D-104: the task's branch goes to `origin`, never by force and without credentials
/// in the answer; without a remote a name is needed.
#[tokio::test]
async fn publish_pushes_the_branch() {
    use crate::publish::{NewRemote, publish_with};
    let f = new_repo().await;
    let gh = Path::new("openchef-no-such-gh");
    let blog = NewRemote {
        name: "blog".into(),
        public: false,
    };
    let alone = publish_with(&f.repo.root, "main", None, &f.git, gh).await;
    assert!(
        matches!(&alone, Err(Error::Invalid(m)) if m.contains("name")),
        "{alone:?}"
    );
    let no_gh = publish_with(&f.repo.root, "main", Some(&blog), &f.git, gh).await;
    assert!(
        matches!(&no_gh, Err(Error::Invalid(m)) if m.contains("gh auth login")),
        "{no_gh:?}"
    );

    let away = tempfile::tempdir().unwrap();
    let bare = away.path().join("blog.git");
    let bare_arg = bare.to_string_lossy().into_owned();
    must(
        &f.git,
        away.path(),
        &["init", "--quiet", "--bare", &bare_arg],
    )
    .await;
    let root = &f.repo.root;
    must(&f.git, root, &["remote", "add", "origin", &bare_arg]).await;
    write(&root.join("draft.txt"), "not committed\n");
    // The name of the remote it has: a push that failed after `gh` is tried again.
    let done = publish_with(root, "main", Some(&blog), &f.git, gh)
        .await
        .unwrap();
    assert!(!done.created && done.uncommitted, "{done:?}");
    let sent = format!("refs/heads/{}", done.branch);
    assert_eq!(
        must(&f.git, &bare, &["rev-parse", &sent]).await,
        must(&f.git, root, &["rev-parse", "HEAD"]).await
    );
    let other = NewRemote {
        name: "shop".into(),
        public: false,
    };
    let refused = publish_with(root, "main", Some(&other), &f.git, gh).await;
    assert!(
        matches!(&refused, Err(Error::Invalid(m)) if m.contains("already")),
        "{refused:?}"
    );
}

/// #575: with another branch checked out, only the task's branch is pushed; the open
/// branch and the user's changes there stay home. A branch that is gone is refused.
#[tokio::test]
async fn publish_pushes_only_the_task_branch() {
    use crate::publish::publish_with;
    let f = new_repo().await;
    let gh = Path::new("openchef-no-such-gh");
    let root = &f.repo.root;
    let away = tempfile::tempdir().unwrap();
    let bare = away.path().join("blog.git");
    let bare_arg = bare.to_string_lossy().into_owned();
    must(
        &f.git,
        away.path(),
        &["init", "--quiet", "--bare", &bare_arg],
    )
    .await;
    must(&f.git, root, &["remote", "add", "origin", &bare_arg]).await;
    must(&f.git, root, &["switch", "--quiet", "-c", "wip"]).await;
    write(&root.join("wip.txt"), "the user's own work\n");
    must(&f.git, root, &["add", "wip.txt"]).await;
    must(&f.git, root, &["commit", "--quiet", "-m", "wip"]).await;
    write(&root.join("draft.txt"), "not committed\n");

    let done = publish_with(root, "main", None, &f.git, gh).await.unwrap();
    assert_eq!(done.branch, "main");
    assert!(!done.created && !done.uncommitted, "{done:?}");
    assert_eq!(
        must(&f.git, &bare, &["rev-parse", "refs/heads/main"]).await,
        must(&f.git, root, &["rev-parse", "main"]).await
    );
    let heads = must(&f.git, &bare, &["for-each-ref", "--format=%(refname)"]).await;
    assert_eq!(heads, "refs/heads/main", "only main was sent");
    assert_eq!(
        must(&f.git, root, &["symbolic-ref", "--short", "HEAD"]).await,
        "wip"
    );
    assert!(root.join("draft.txt").exists());

    let gone = publish_with(root, "feature", None, &f.git, gh).await;
    assert!(
        matches!(&gone, Err(Error::Invalid(m)) if m.contains("no branch feature")),
        "{gone:?}"
    );
    // A revision is no branch, though rev-parse would resolve it.
    let revision = publish_with(root, "main~0", None, &f.git, gh).await;
    assert!(
        matches!(&revision, Err(Error::Invalid(m)) if m.contains("no branch main~0")),
        "{revision:?}"
    );
}

/// D-104: without a remote, `gh` makes the repository, private unless asked otherwise.
#[cfg(unix)]
#[tokio::test]
async fn publish_makes_the_github_repository() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::publish::{NewRemote, publish_with};
    let f = new_repo().await;
    let away = tempfile::tempdir().unwrap();
    let bare = away.path().join("blog.git");
    let said = away.path().join("said");
    let gh = away.path().join("gh");
    write(
        &gh,
        &format!(
            "#!/bin/sh\necho \"$@\" > '{}'\ngit init --quiet --bare '{bare}' && git remote add origin '{bare}'\n",
            said.display(),
            bare = bare.display(),
        ),
    );
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let blog = NewRemote {
        name: "blog".into(),
        public: false,
    };
    let done = publish_with(&f.repo.root, "main", Some(&blog), &f.git, &gh)
        .await
        .unwrap();
    assert!(done.created && !done.uncommitted, "{done:?}");
    assert_eq!(
        read(&said).trim(),
        "repo create blog --private --source . --remote origin"
    );
    assert!(bare.join("refs").join("heads").join(&done.branch).exists());
}
