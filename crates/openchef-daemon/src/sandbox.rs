//! Each sandboxed task's policy (§21.3, D-036): what its agents and verification
//! commands may write and read, built from the task's worktree, the agent CLI and
//! OpenChef's own private files.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openchef_config::Paths;
use openchef_core::Task;
use openchef_gitws::linked_git_dirs;
use openchef_procs::Confine;
use openchef_runtime::cursor::is_cursor_cli;
use openchef_sandbox::{
    AgentCli, Policy, agent_env, agent_state, private_dir, runtime_support, sandbox_env, wrap,
};

/// Builds sandbox policies for one daemon.
#[derive(Debug, Clone)]
pub(crate) struct Sandboxes {
    /// This executable: the Linux helper is `openchef __sandbox`.
    pub(crate) exe: PathBuf,
    /// The user's home directory.
    pub(crate) home: PathBuf,
    /// OpenChef's home.
    pub(crate) paths: Paths,
    /// OpenChef's own files, never readable inside the sandbox.
    pub(crate) private: Vec<PathBuf>,
    /// The ACP agents configured (D-095): registry id → the executable it starts.
    pub(crate) acp: Arc<std::collections::BTreeMap<String, PathBuf>>,
}

/// A policy with the environment variables it needs.
pub(crate) struct Confinement {
    pub(crate) confine: Confine,
    /// What `confine` enforces, with its paths resolved.
    policy: Policy,
    pub(crate) env: Vec<(String, String)>,
}

/// The command of the `cursor` runtime: Grok Build or Cursor CLI.
pub(crate) const CURSOR: &str = openchef_config::Runtime::Cursor.binary();

/// The agent CLI a runtime name stands for.
fn cli(runtime: &str) -> Option<AgentCli> {
    match runtime {
        "claude" => Some(AgentCli::Claude),
        "codex" => Some(AgentCli::Codex),
        "agy" => Some(AgentCli::Agy),
        "opencode" => Some(AgentCli::OpenCode),
        "cursor" => Some(AgentCli::Cursor),
        _ => None,
    }
}

/// Whether `runtime`'s sessions run in OpenChef's sandbox whatever the task's backend:
/// a CLI with no sandbox of its own (OpenCode, D-090) or whose own one is off (Cursor,
/// D-091).
pub(crate) fn always_confined(runtime: &str) -> bool {
    match cli(runtime) {
        // An ACP agent of the registry (`None`, D-095): its own sandbox is unknown.
        Some(AgentCli::OpenCode | AgentCli::Cursor | AgentCli::CursorDated) | None => true,
        Some(AgentCli::Claude | AgentCli::Codex | AgentCli::Agy) => false,
    }
}

/// Whether a session of `t` on `runtime` starts in OpenChef's sandbox.
pub(crate) fn confined(t: &Task, runtime: &str) -> bool {
    t.backend == openchef_core::Backend::Sandbox || always_confined(runtime)
}

/// The owner of `home`: names Claude's per-user temp directory without `unsafe`.
fn uid_of(home: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(home).map_or(0, |m| m.uid())
    }
    #[cfg(not(unix))]
    {
        // No uid here; the value only names a Unix temp directory. Not a Result.
        let _ = home;
        0
    }
}

impl Sandboxes {
    /// The policy every process of `t` shares: the worktree, a private temp dir, the
    /// repository's caches, its git directories and the toolchains.
    fn base(&self, t: &Task) -> Result<(Policy, Vec<(String, String)>), String> {
        let Some(worktree) = &t.worktree else {
            return Err(format!("task {} has no workspace yet", t.id));
        };
        let sandbox = self.paths.home.join("sandbox");
        let temp =
            private_dir(&sandbox.join("tmp").join(t.id.as_str())).map_err(|e| e.to_string())?;
        // Worktrees live in <worktrees>/<repo-id>/<task>, so the parent names the repo;
        // a folder task (D-049) works in the user's folder and gets a cache of its own.
        let repo = if t.workspace == openchef_core::Workspace::Git {
            worktree
                .parent()
                .and_then(Path::file_name)
                .map_or_else(|| OsString::from("default"), std::ffi::OsStr::to_os_string)
        } else {
            OsString::from(format!("folder-{}", t.id))
        };
        let cache = private_dir(&sandbox.join("cache").join(repo)).map_err(|e| e.to_string())?;
        let mut writable = vec![worktree.clone(), temp.clone(), cache.clone()];
        let mut readable = Policy::toolchains(&self.home);
        // The agent's `ask_user` MCP server is this executable (#354); it holds only the
        // task's ask-only token (D-048).
        readable.push(self.exe.clone());
        // The worktree's own admin directory (index, HEAD) is writable and the
        // repository's common directory (objects, refs, config) readable. Both come
        // from the user's repository, never from the worktree's `.git` file: the agent
        // can rewrite that file, and the sandbox would then open whatever it names.
        if t.workspace == openchef_core::Workspace::Git
            && let Some(dirs) = linked_git_dirs(&t.repo_root, worktree)
        {
            writable.push(dirs.admin);
            readable.push(dirs.common);
        }
        let policy = Policy {
            home: self.home.clone(),
            writable,
            readable,
            private: self.private.clone(),
            protected: Vec::new(),
        };
        Ok((policy, sandbox_env(&temp, &cache)))
    }

    fn confinement(
        &self,
        policy: &Policy,
        env: Vec<(String, String)>,
    ) -> Result<Confinement, String> {
        // Resolve once, so a bad path fails the session before any process starts.
        let policy = policy.canonical().map_err(|e| e.to_string())?;
        let (exe, enforced) = (self.exe.clone(), policy.clone());
        let confine: Confine =
            Arc::new(move |spec| wrap(&enforced, spec, &exe).map_err(|e| e.to_string()));
        Ok(Confinement {
            confine,
            policy,
            env,
        })
    }

    /// What must run before a session can start confined (#717).
    pub(crate) fn preparation(self) -> openchef_engine::PrepareSandbox {
        Arc::new(move |t, agent| {
            if !confined(t, &agent.runtime) {
                return Ok(None);
            }
            let policy = self.session(t, &agent.runtime)?.policy;
            openchef_sandbox::prepare(&policy, &self.exe).map_err(|e| e.to_string())
        })
    }

    /// The confinement of an agent session of `t` on `runtime`: the task's policy plus
    /// the CLI's own state, which `--resume` needs, and the variables it needs to find
    /// that state. A CLI that cannot run confined on this OS (agy on Windows) is refused.
    pub(crate) fn session(&self, t: &Task, runtime: &str) -> Result<Confinement, String> {
        let (mut policy, env) = self.base(t)?;
        if let Some(command) = self.acp.get(runtime) {
            policy.writable.extend(acp_state(command, &self.home));
            policy.readable.extend(program_folder(command, &self.home));
            let mut env = with_env(env, acp_env());
            if let Some(ask) = crate::qwen::ask_settings(runtime, &self.paths.home)? {
                policy.readable.push(ask.dir);
                env = with_env(env, ask.env);
            }
            return self.confinement(&policy, env);
        }
        let Some(cli) = cli(runtime) else {
            return Err(format!("runtime {runtime} cannot run sandboxed yet"));
        };
        runtime_support(cli).map_err(|e| e.to_string())?;
        // Looked at for every session, as the runtime does (D-107).
        if matches!(cli, AgentCli::Cursor) && is_cursor_cli(Path::new(CURSOR)) {
            return self.cursor_cli(t, policy, env);
        }
        let state = agent_state(cli, &self.home, uid_of(&self.home));
        // The CLI cannot create entries itself in a state home that holds protected
        // files: its session directories and SQLite journals are made first.
        state.prepare().map_err(|e| e.to_string())?;
        policy.writable.extend(state.writable);
        policy.protected.extend(state.protected);
        policy.readable.extend(state.readable);
        policy.readable.extend(self.program_dir(runtime));
        self.confinement(&policy, with_env(env, agent_env(cli, &self.home)))
    }

    /// The confinement of a Cursor CLI session (D-107). Its settings and sessions are in
    /// the task's private folder; of the user's it writes only its record of edits.
    fn cursor_cli(
        &self,
        t: &Task,
        mut policy: Policy,
        env: Vec<(String, String)>,
    ) -> Result<Confinement, String> {
        let own = self.cursor_home(t)?;
        let env = with_env(env, openchef_runtime::cursor::cli_home_env(&own));
        let env = with_env(env, acp_env());
        let state = agent_state(AgentCli::CursorDated, &self.home, uid_of(&self.home));
        state.prepare().map_err(|e| e.to_string())?;
        policy.writable.extend(state.writable);
        policy.readable.extend(state.readable);
        policy.readable.extend(self.program_dir("cursor"));
        if cfg!(windows)
            && let Some(drive) = t.worktree.as_ref().and_then(|w| w.ancestors().last())
        {
            // One of the places the CLI protects is `/tmp/node-compile-cache`, which
            // Windows reads on the current drive: it must resolve `\tmp` if that exists.
            policy.readable.push(drive.join("tmp/node-compile-cache"));
        }
        self.confinement(
            &policy,
            with_env(env, agent_env(AgentCli::CursorDated, &self.home)),
        )
    }

    /// The folder Cursor CLI keeps `t`'s settings and sessions in. The settings are made
    /// again for every session: an agent could change there which commands ask.
    fn cursor_home(&self, t: &Task) -> Result<PathBuf, String> {
        let tmp = self.paths.home.join("sandbox").join("tmp");
        let own =
            private_dir(&tmp.join(t.id.as_str()).join("cursor")).map_err(|e| e.to_string())?;
        let settings = own.join("cli-config.json");
        match std::fs::remove_file(&settings) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(format!("remove {}: {e}", settings.display()))
            }
            Ok(()) | Err(_) => Ok(own),
        }
    }

    /// The folders of the program a session of `runtime` starts, read-only (#488): a CLI
    /// that runs its own executable again from inside the sandbox (OpenCode 2.x) works
    /// wherever it is installed. Never the home folder itself; a folder holding
    /// OpenChef's own files fails the session's grant check (closed).
    fn program_dir(&self, runtime: &str) -> Vec<PathBuf> {
        let Ok(runtime) = runtime.parse::<openchef_config::Runtime>() else {
            return Vec::new();
        };
        // The script behind a Node program is the CLI itself (Cursor CLI, D-107).
        openchef_runtime::resolve_launch(Path::new(runtime.binary()))
            .map_or_default(|l| program_folder(&l.script.unwrap_or(l.program), &self.home))
    }

    /// The confinement of `t`'s verification commands.
    pub(crate) fn verify(&self, t: &Task) -> Result<(Confine, Vec<(OsString, OsString)>), String> {
        let (policy, env) = self.base(t)?;
        let c = self.confinement(&policy, env)?;
        let env = c
            .env
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Ok((c.confine, env))
    }
}

/// The folders an ACP agent keeps its state in (D-095), writable: those named after its
/// command that exist (`~/.qwen`, `~/.config/goose`, `~/.local/share/kiro-cli` …). Its
/// own settings are among them; the sandbox still bounds every file outside them and
/// the task.
fn acp_state(command: &Path, home: &Path) -> Vec<PathBuf> {
    let Some(name) = command.file_stem().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    [
        home.join(format!(".{name}")),
        home.join(".config").join(name),
        home.join(".local").join("share").join(name),
        home.join(".local").join("state").join(name),
        home.join(".cache").join(name),
    ]
    .into_iter()
    .filter(|d| d.is_dir())
    .collect()
}

/// The variables a confined ACP agent gets. On Windows a daemon started from Git Bash
/// hands its console's `MSYSTEM` and `TERM` on, and an agent that sees them (Qwen Code)
/// runs its commands in Git Bash, which cannot start in an `AppContainer` (#539, as
/// #505). Emptied, the agent uses `ComSpec`. Elsewhere nothing is needed.
fn acp_env() -> Vec<(String, String)> {
    if cfg!(windows) {
        ["MSYSTEM", "TERM"]
            .map(|k| (k.to_owned(), String::new()))
            .to_vec()
    } else {
        Vec::new()
    }
}

/// `program`'s folder, and when `program` is a link, as npm makes on Linux and macOS,
/// the folder of the file behind it (#541). Never `home` or a folder above it.
fn program_folder(program: &Path, home: &Path) -> Vec<PathBuf> {
    let behind = std::fs::read_link(program)
        .and_then(|_| std::fs::canonicalize(program))
        .ok();
    let real_home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    program
        .parent()
        .into_iter()
        .chain(behind.as_deref().and_then(package_folder))
        .filter(|d| !home.starts_with(d) && !real_home.starts_with(d))
        .map(Path::to_path_buf)
        .collect()
}

/// The npm package `file` belongs to (`node_modules/<name>` or
/// `node_modules/@<scope>/<name>`), since its script loads the rest of the package; the
/// file's own folder outside npm.
fn package_folder(file: &Path) -> Option<&Path> {
    let is_modules = |d: &Path| d.file_name().is_some_and(|n| n == "node_modules");
    let is_scope = |d: &Path| {
        d.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('@'))
            && d.parent().is_some_and(is_modules)
    };
    file.ancestors()
        .skip(1)
        .find(|d| d.parent().is_some_and(|p| is_modules(p) || is_scope(p)))
        .or_else(|| file.parent())
}

/// `env` with `extra` replacing variables of the same name.
pub(crate) fn with_env(
    mut env: Vec<(String, String)>,
    extra: Vec<(String, String)>,
) -> Vec<(String, String)> {
    env.retain(|(k, _)| !extra.iter().any(|(e, _)| e == k));
    env.extend(extra);
    env
}

/// `sandbox/check` against this machine's OS sandbox.
pub(crate) fn system_check_methods() -> std::collections::HashMap<String, crate::Method> {
    check_methods(|| {
        openchef_sandbox::check()
            .map(|s| format!("{}: {}", s.mechanism, s.detail))
            .map_err(|e| e.to_string())
    })
}

/// `sandbox/check` (D-067): whether tasks can be sandboxed here, from `check` (the
/// platform's own check in the daemon).
pub fn check_methods(
    check: impl Fn() -> Result<String, String> + Send + Sync + 'static,
) -> std::collections::HashMap<String, crate::Method> {
    let check = Arc::new(check);
    let mut methods: std::collections::HashMap<String, crate::Method> =
        std::collections::HashMap::new();
    methods.insert(
        openchef_api::METHOD_SANDBOX_CHECK.into(),
        Arc::new(move |_conn, _params, _cancel| {
            let check = Arc::clone(&check);
            Box::pin(async move {
                let checked = tokio::task::spawn_blocking(move || check())
                    .await
                    .unwrap_or_else(|e| Err(format!("check task: {e}")));
                let wire = match checked {
                    Ok(how) => openchef_api::SandboxCheckWire {
                        supported: true,
                        reason: Some(how),
                    },
                    Err(why) => openchef_api::SandboxCheckWire {
                        supported: false,
                        reason: Some(why),
                    },
                };
                crate::tasks::encode(&wire)
            })
        }),
    );
    methods
}

#[cfg(test)]
mod tests {
    use openchef_config::Paths;

    use super::{Sandboxes, acp_state, always_confined, program_folder, with_env};

    /// D-095: an ACP agent may write the folders named after its command that exist,
    /// and nothing else of the home folder.
    #[test]
    fn an_acp_agent_writes_its_own_folders() {
        let home = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let own = [
            home.path().join(".qwen"),
            home.path().join(".config").join("qwen"),
        ];
        for d in &own {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap_or_else(|e| panic!("{e}"));
        let got = acp_state(&home.path().join("bin").join("qwen"), home.path());
        assert_eq!(got, own);
    }

    /// #488: a session may read its program's folder, never the home folder or `/`.
    #[test]
    fn the_programs_folder_is_readable() {
        let home = std::path::Path::new("/home/u");
        assert_eq!(
            program_folder(&home.join("oc251").join("opencode"), home),
            [home.join("oc251")]
        );
        let none: [std::path::PathBuf; 0] = [];
        assert_eq!(program_folder(&home.join("opencode"), home), none);
        assert_eq!(
            program_folder(std::path::Path::new("/opencode"), home),
            none
        );
    }

    /// #541: npm links a command to a script of its package, and the session reads that
    /// package too; a link to a file in the home folder opens nothing more.
    #[cfg(unix)]
    #[test]
    fn the_package_behind_a_link_is_readable() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        let bin = home.join("node/bin");
        let modules = home.join("node/lib/node_modules");
        let link = |name: &str, file: &std::path::Path| {
            for d in [Some(bin.as_path()), file.parent()].into_iter().flatten() {
                std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
            }
            std::fs::write(file, "").unwrap_or_else(|e| panic!("{e}"));
            std::os::unix::fs::symlink(file, bin.join(name)).unwrap_or_else(|e| panic!("{e}"));
            program_folder(&bin.join(name), &home)
        };
        assert_eq!(
            link("qwen", &modules.join("@qwen-code/qwen-code/cli-entry.js")),
            [bin.clone(), modules.join("@qwen-code/qwen-code")]
        );
        assert_eq!(
            link("cline", &modules.join("cline/dist/cli.js")),
            [bin.clone(), modules.join("cline")]
        );
        assert_eq!(
            link("goose", &home.join("goose-1/goose")),
            [bin.clone(), home.join("goose-1")]
        );
        assert_eq!(link("loose", &home.join("loose")), [bin]);
    }
    use crate::policy::tests::test_task;

    /// The git directories come from the task's repository: a worktree whose `.git`
    /// file names another directory does not get that directory.
    #[test]
    fn git_dirs_come_from_the_repository() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let paths = Paths::in_home(&dir.path().join("oc")).unwrap_or_else(|e| panic!("{e}"));
        let repo = dir.path().join("repo");
        let ws = paths.worktrees.join("repo-1").join("t");
        let admin = repo.join(".git/worktrees/t");
        for d in [&ws, &admin] {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
        }
        let write = |p: std::path::PathBuf, s: String| {
            std::fs::write(p, s).unwrap_or_else(|e| panic!("{e}"));
        };
        write(
            admin.join("gitdir"),
            format!("{}\n", ws.join(".git").display()),
        );
        let hostile = dir.path().join("startup/x/y");
        write(ws.join(".git"), format!("gitdir: {}\n", hostile.display()));
        let s = Sandboxes {
            exe: "/bin/openchef".into(),
            home: dir.path().to_path_buf(),
            paths: paths.clone(),
            private: vec![paths.state.clone()],
            acp: std::sync::Arc::default(),
        };
        let mut t = test_task(&ws, openchef_core::PermissionMode::Manual);
        t.repo_root = repo.clone();
        let (policy, _) = s.base(&t).unwrap_or_else(|e| panic!("{e}"));
        assert!(policy.writable.contains(&admin), "{:?}", policy.writable);
        assert!(policy.readable.contains(&repo.join(".git")));
        for p in policy.writable.iter().chain(&policy.readable) {
            assert!(
                !hostile.starts_with(p),
                "{} opened from the .git file",
                p.display()
            );
        }
        // A worktree the repository does not record gets no git directory at all.
        write(admin.join("gitdir"), "/elsewhere/.git\n".into());
        let (policy, _) = s.base(&t).unwrap_or_else(|e| panic!("{e}"));
        assert!(!policy.writable.contains(&admin));
        assert!(!policy.readable.contains(&repo.join(".git")));
    }

    #[test]
    fn session_policy_covers_the_task() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let paths = Paths::in_home(&dir.path().join("oc")).unwrap_or_else(|e| panic!("{e}"));
        let ws = paths.worktrees.join("repo-1").join("t");
        std::fs::create_dir_all(&ws).unwrap_or_else(|e| panic!("{e}"));
        let s = Sandboxes {
            exe: dir.path().join("openchef"),
            home: dir.path().to_path_buf(),
            paths: paths.clone(),
            private: vec![paths.state.clone()],
            acp: std::sync::Arc::new([("qwen-code".into(), dir.path().join("qwen"))].into()),
        };
        let t = test_task(&ws, openchef_core::PermissionMode::Manual);
        let (policy, env) = s.base(&t).unwrap_or_else(|e| panic!("{e}"));
        assert!(policy.writable.contains(&ws));
        let temp = paths.home.join("sandbox").join("tmp").join(t.id.as_str());
        assert!(temp.is_dir() && policy.writable.contains(&temp));
        let cache = paths.home.join("sandbox").join("cache").join("repo-1");
        assert!(policy.writable.contains(&cache), "per-repository cache");
        // #354: the agent starts this executable as its `ask_user` MCP server.
        assert!(policy.readable.contains(&s.exe), "{:?}", policy.readable);
        assert!(env.contains(&("TMPDIR".to_owned(), temp.to_string_lossy().into_owned())));
        assert!(s.session(&t, "claude").is_ok());
        // agy keeps its login in Credential Manager, out of an AppContainer's reach.
        assert_eq!(s.session(&t, "agy").is_err(), cfg!(windows));
        let codex = s.session(&t, "codex").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            codex.env.iter().any(|(k, _)| k == "CODEX_HOME"),
            cfg!(windows),
            "Codex finds its home through CODEX_HOME on Windows"
        );
        // #539: Git Bash's variables would make an ACP agent run its commands there.
        let acp = s.session(&t, "qwen-code").unwrap_or_else(|e| panic!("{e}"));
        for var in ["MSYSTEM", "TERM"] {
            assert_eq!(
                acp.env.contains(&(var.to_owned(), String::new())),
                cfg!(windows),
                "{var}"
            );
        }
        // D-169: Qwen Code can read the rule that makes it ask, and cannot change it.
        let rule = std::fs::canonicalize(paths.home.join("sandbox").join("qwen"))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(acp.policy.readable.contains(&rule), "{:?}", acp.policy);
        assert!(!acp.policy.writable.iter().any(|w| rule.starts_with(w)));
        assert!(
            acp.env
                .iter()
                .any(|(k, _)| k == "QWEN_CODE_SYSTEM_SETTINGS_PATH")
        );
        assert!(s.session(&t, "fake").is_err(), "unknown CLIs fail closed");
        // D-107: Cursor CLI's settings are the task's own and new for every session; its
        // sessions stay, so one can be resumed.
        let own = s.cursor_home(&t).unwrap_or_else(|e| panic!("{e}"));
        assert!(own.starts_with(&temp), "{}", own.display());
        for f in ["cli-config.json", "acp-config.json"] {
            std::fs::write(own.join(f), "{}").unwrap_or_else(|e| panic!("{e}"));
        }
        assert_eq!(s.cursor_home(&t).as_ref(), Ok(&own));
        assert!(!own.join("cli-config.json").exists() && own.join("acp-config.json").exists());
        let (policy, env) = s.base(&t).unwrap_or_else(|e| panic!("{e}"));
        let cursor = s
            .cursor_cli(&t, policy, env)
            .unwrap_or_else(|e| panic!("{e}"));
        for var in ["CURSOR_CONFIG_DIR", "CURSOR_DATA_DIR"] {
            let value = own.to_string_lossy().into_owned();
            assert!(cursor.env.contains(&(var.to_owned(), value)), "{var}");
        }
        let mut none = t.clone();
        none.worktree = None;
        assert!(s.verify(&none).is_err());
    }

    /// OpenCode has no sandbox of its own: only its sessions are confined on a host
    /// task (D-090).
    #[test]
    fn opencode_is_always_confined() {
        assert!(always_confined("opencode"));
        assert!(always_confined("cursor"));
        assert!(always_confined("qwen-code"), "an ACP agent (D-095)");
        for runtime in ["claude", "codex", "agy"] {
            assert!(!always_confined(runtime), "{runtime}");
        }
    }

    #[test]
    fn extra_env_replaces() {
        let env = with_env(
            vec![("TMPDIR".into(), "/tmp".into()), ("A".into(), "1".into())],
            vec![("TMPDIR".into(), "/t".into())],
        );
        assert_eq!(
            env,
            [
                ("A".to_owned(), "1".to_owned()),
                ("TMPDIR".to_owned(), "/t".to_owned())
            ]
        );
    }

    /// The daemon's own policy, enforced by the real kernel: a verification command of
    /// a sandboxed task in a linked worktree of a repository under the home directory
    /// can run git and write its worktree, and cannot read a secret or OpenChef's state.
    #[cfg(target_os = "macos")]
    #[test]
    fn verify_confinement_is_enforced() {
        use std::process::Command;

        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        let paths = Paths::in_home(&home.join(".openchef")).unwrap_or_else(|e| panic!("{e}"));
        paths.ensure_dirs().unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&paths.state, "db").unwrap_or_else(|e| panic!("{e}"));
        let repo = home.join("code/repo");
        std::fs::create_dir_all(&repo).unwrap_or_else(|e| panic!("{e}"));
        let git = |dir: &std::path::Path, args: &[&str]| {
            let ok = Command::new("git").arg("-C").arg(dir).args(args).status();
            assert!(ok.is_ok_and(|s| s.success()), "git {args:?}");
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(
            &repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        );
        let ws = paths.worktrees.join("repo-1").join("t");
        git(&repo, &["worktree", "add", "-q", &ws.to_string_lossy()]);
        std::fs::write(home.join("secret.txt"), "s3cret").unwrap_or_else(|e| panic!("{e}"));
        let s = Sandboxes {
            exe: "/unused".into(),
            home: home.clone(),
            paths: paths.clone(),
            private: vec![paths.state.clone()],
            acp: std::sync::Arc::default(),
        };
        let mut t = test_task(&ws, openchef_core::PermissionMode::Manual);
        t.repo_root = repo.clone();
        t.backend = openchef_core::Backend::Sandbox;
        let (confine, env) = s.verify(&t).unwrap_or_else(|e| panic!("{e}"));
        let sh = |script: &str| {
            let spec = openchef_procs::Spec {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
                dir: Some(ws.clone()),
                env: env.clone(),
                stderr: openchef_procs::Stderr::Discard,
            };
            let w = confine(spec).unwrap_or_else(|e| panic!("{e}"));
            Command::new(&w.program)
                .args(&w.args)
                .current_dir(&ws)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .envs(w.env.iter().map(|(k, v)| (k, v)))
                .output()
                .unwrap_or_else(|e| panic!("{e}"))
        };
        let ok = sh("echo x > out.txt && git status --short && echo t > \"$TMPDIR/t\"");
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stderr)
        );
        assert!(ws.join("out.txt").exists());
        // zsh, macOS' default shell, keeps here documents in files named by TMPPREFIX, not
        // in TMPDIR: agents write files this way.
        if std::path::Path::new("/bin/zsh").exists() {
            let here = sh("/bin/zsh -c 'cat <<EOF\nhere\nEOF'");
            assert_eq!(
                String::from_utf8_lossy(&here.stdout),
                "here\n",
                "{}",
                String::from_utf8_lossy(&here.stderr)
            );
        }
        for denied in [
            format!("cat '{}'", home.join("secret.txt").display()),
            format!("cat '{}'", paths.state.display()),
            format!("echo x > '{}'", home.join("escape.txt").display()),
            format!("echo x > '{}'", repo.join("in-main-checkout.txt").display()),
        ] {
            assert!(!sh(&denied).status.success(), "allowed: {denied}");
        }
    }
}
