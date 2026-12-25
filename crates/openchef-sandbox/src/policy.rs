//! The policy intent (§21.3): what a confined process may write and read. The same
//! intent drives Seatbelt on macOS and Landlock on Linux.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;

/// What a confined process may touch. Everything under `home` is unreadable except
/// `readable` and `writable`; nothing is writable except `writable` (and a few devices);
/// `protected` stays read-only and `private` unreadable even inside an allowed directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// The user's home directory.
    pub home: PathBuf,
    /// Read-write: the worktree, the session's temp dir, the agent CLI's state, caches.
    pub writable: Vec<PathBuf>,
    /// Read-only additions under `home`: toolchains, git configuration, the
    /// repository's git directory.
    pub readable: Vec<PathBuf>,
    /// Never readable or writable: OpenChef's own state and secrets.
    pub private: Vec<PathBuf>,
    /// Read-only even inside a writable path, and never created there: the files of an
    /// agent CLI's state home that make it run a command (see [`agent_state`]).
    #[serde(default)]
    pub protected: Vec<PathBuf>,
}

impl Policy {
    /// The policy with every path absolute and resolved through symlinks where it
    /// exists (Seatbelt and Landlock both check the real path: `/tmp` is
    /// `/private/tmp` on macOS, `/etc/resolv.conf` points into `/run` on Linux).
    /// Paths that do not exist yet are kept as given.
    ///
    /// # Errors
    ///
    /// [`Error::Policy`] for a relative path; on Windows also for a junction a sandboxed
    /// process may have made (D-051), which the resolved paths would no longer show.
    pub fn canonical(&self) -> Result<Self, Error> {
        #[cfg(windows)]
        crate::appcontainer::refuse_links(self)?;
        let one = |p: &PathBuf| -> Result<PathBuf, Error> {
            if !p.is_absolute() {
                return Err(Error::Policy(format!(
                    "{} is not an absolute path",
                    p.display()
                )));
            }
            Ok(resolve(p))
        };
        let many = |ps: &[PathBuf]| -> Result<Vec<PathBuf>, Error> {
            let mut out: Vec<PathBuf> = ps.iter().map(one).collect::<Result<_, _>>()?;
            out.sort();
            out.dedup();
            Ok(out)
        };
        // A protected path that is a symbolic link stays protected as a link too, so
        // the link cannot be replaced, and its target cannot be written through it.
        let mut protected = many(&self.protected)?;
        for p in &self.protected {
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                protected.push(resolve(parent).join(name));
            }
        }
        protected.sort();
        protected.dedup();
        Ok(Self {
            home: one(&self.home)?,
            writable: many(&self.writable)?,
            readable: many(&self.readable)?,
            private: many(&self.private)?,
            protected,
        })
    }

    /// The toolchain and configuration locations under `home` that builds and agents
    /// read (S1, S2): language toolchains, version managers, git configuration.
    #[must_use]
    pub fn toolchains(home: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = [
            ".local/bin",
            ".local/share",
            ".cargo",
            ".rustup",
            ".nvm",
            ".volta",
            ".bun",
            ".npm-global",
            ".asdf",
            ".pyenv",
            ".sdkman",
            "go",
            ".gitconfig",
            ".config/git",
        ]
        .iter()
        .map(|rel| home.join(rel))
        .collect();
        if cfg!(target_os = "macos") {
            // Claude Code reads its login from the Keychain through securityd.
            out.push(home.join("Library/Keychains"));
        }
        if cfg!(windows) {
            // Per-user installs on Windows (S3 D.12): npm's global packages (Codex),
            // Python from python.org, scoop.
            out.extend(
                [
                    "AppData/Roaming/npm",
                    "AppData/Local/Programs/Python",
                    "scoop",
                ]
                .iter()
                .map(|rel| home.join(rel)),
            );
        }
        out
    }
}

/// `p` resolved through symlinks when it exists; an existing parent resolves the rest.
fn resolve(p: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(p) {
        return real;
    }
    match (p.parent(), p.file_name()) {
        (Some(parent), Some(name)) if parent != p => resolve(parent).join(name),
        _ => p.to_path_buf(),
    }
}

/// Grants `p` read-write, unless it is or holds a protected path. Landlock cannot deny
/// a path inside a granted one, and an `AppContainer` grant is inherited by everything
/// below it (#290), so a directory holding a protected path is only readable, and each
/// of its entries is granted on its own (the same way down to the protected path, which
/// stays read-only). The cost: no new entry can be made in such a directory itself,
/// only inside its writable entries ([`AgentState::prepare`] makes the ones a session
/// needs). Symbolic links and junctions among the entries are not followed: Landlock
/// would grant their target.
#[cfg(any(target_os = "linux", windows))]
pub(crate) fn split(
    p: PathBuf,
    protected: &[PathBuf],
    ro: &mut Vec<PathBuf>,
    rw: &mut Vec<PathBuf>,
) {
    if protected.iter().any(|q| p.starts_with(q)) {
        ro.push(p);
        return;
    }
    if !protected.iter().any(|q| q.starts_with(&p)) {
        rw.push(p);
        return;
    }
    // An unreadable directory is left out (nothing in it is granted): fail closed.
    let entries: Vec<std::fs::DirEntry> =
        std::fs::read_dir(&p).map_or_else(|_| Vec::new(), |d| d.filter_map(Result::ok).collect());
    ro.push(p);
    for e in entries {
        if e.file_type().is_ok_and(|t| !t.is_symlink()) {
            split(e.path(), protected, ro, rw);
        }
    }
}

/// An agent CLI whose own state must stay writable inside the sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentCli {
    /// Claude Code.
    Claude,
    /// Codex.
    Codex,
    /// Antigravity.
    Agy,
    /// OpenCode.
    OpenCode,
    /// Grok Build, installed as `cursor-agent` (D-091).
    Cursor,
    /// Cursor CLI, the builds named by date (D-107).
    CursorDated,
}

/// What a sandboxed agent CLI may write of its own state (S1 §4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentState {
    /// Read-write: the CLI's state home, where it keeps its transcripts (`--resume`
    /// needs them), logins, caches and logs.
    pub writable: Vec<PathBuf>,
    /// Read-only inside `writable`: what makes the CLI run a command, or changes its
    /// rules, in every later session, including the unconfined ones (Chef, a task
    /// outside the sandbox, the user's own terminal). An agent that could edit these
    /// would escape the sandbox the next time the CLI starts outside it.
    pub protected: Vec<PathBuf>,
    /// The session-state directories, created before the session starts: a directory
    /// that holds a protected path is split into its existing entries, so the CLI could
    /// not create these there.
    pub dirs: Vec<PathBuf>,
    /// Read-only paths outside `writable` that the CLI reads at start (its settings or
    /// login). Unix sandboxes read the home anyway; an `AppContainer` reads only what it
    /// is granted (#478). A path that does not exist opens nothing itself, but lets the
    /// CLI resolve the directories above it.
    pub readable: Vec<PathBuf>,
}

impl AgentState {
    /// Makes what the session will need in the read-only directories of the state home,
    /// before it starts (#290): the session directories, and an empty `-wal` and `-shm`
    /// next to every SQLite database there (`*.sqlite`), which SQLite creates when it
    /// opens one. A database that appears later (a CLI upgrade) cannot be opened in the
    /// sandbox until the CLI ran once outside it. Existing files are left as they are.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when a directory or file cannot be made.
    pub fn prepare(&self) -> Result<(), Error> {
        let fail = |p: &Path, e: std::io::Error| {
            Error::Unavailable(format!("prepare {}: {e}", p.display()))
        };
        for dir in &self.dirs {
            std::fs::create_dir_all(dir).map_err(|e| fail(dir, e))?;
        }
        for dir in self.read_only_dirs() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for db in entries.filter_map(Result::ok).map(|e| e.path()) {
                if db.extension().is_none_or(|x| x != "sqlite") || !db.is_file() {
                    continue;
                }
                for suffix in ["-wal", "-shm"] {
                    let mut name = db.as_os_str().to_os_string();
                    name.push(suffix);
                    let journal = PathBuf::from(name);
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&journal)
                    {
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(fail(&journal, e)),
                    }
                }
            }
        }
        Ok(())
    }

    /// The directories of the state home the sandbox leaves read-only.
    fn read_only_dirs(&self) -> Vec<PathBuf> {
        holders(&self.writable, &self.protected)
    }
}

/// The directories that hold a protected path: each writable path above one, and the
/// directories between them. Whoever replaces one of these replaces what it holds.
pub(crate) fn holders(writable: &[PathBuf], protected: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for w in writable {
        for q in protected.iter().filter(|q| q.starts_with(w) && *q != w) {
            for a in q.ancestors().skip(1).take_while(|a| a.starts_with(w)) {
                if !out.iter().any(|o| o == a) {
                    out.push(a.to_path_buf());
                }
            }
        }
    }
    out
}

/// Claude Code: its settings (hooks, status line, permissions), instructions, and the
/// directories of hooks, agents, commands, skills, plugins and output styles.
const CLAUDE_PROTECTED: &[&str] = &[
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/CLAUDE.md",
    ".claude/hooks",
    ".claude/agents",
    ".claude/commands",
    ".claude/skills",
    ".claude/plugins",
    ".claude/output-styles",
];
/// Claude Code's session state: transcripts (`--resume`), todos, shell snapshots,
/// plans, checkpoints, logs and caches (the state Claude Code keeps apart from its
/// configuration).
const CLAUDE_DIRS: &[&str] = &[
    ".claude/projects",
    ".claude/sessions",
    ".claude/todos",
    ".claude/shell-snapshots",
    ".claude/statsig",
    ".claude/plans",
    ".claude/file-history",
    ".claude/session-env",
    ".claude/backups",
    ".claude/logs",
    ".claude/debug",
    ".claude/cache",
    ".claude/paste-cache",
    ".claude/telemetry",
];
/// Codex: `config.toml` (`notify`, MCP servers, profiles), instructions, execution
/// policy rules, prompts, skills and plugins.
const CODEX_PROTECTED: &[&str] = &[
    ".codex/config.toml",
    ".codex/AGENTS.md",
    ".codex/AGENTS.override.md",
    ".codex/rules",
    ".codex/prompts",
    ".codex/skills",
    ".codex/plugins",
];
/// Codex's session state: rollouts (`thread/resume`), shell snapshots, logs, caches.
const CODEX_DIRS: &[&str] = &[
    ".codex/sessions",
    ".codex/archived_sessions",
    ".codex/shell_snapshots",
    ".codex/log",
    ".codex/tmp",
    ".codex/cache",
];
/// agy: its settings (MCP servers, tool permissions), instructions, trusted folders,
/// commands, extensions, skills, its own binaries, and OpenChef's agy settings under
/// the default `cli_dir_name` (D-015).
const AGY_PROTECTED: &[&str] = &[
    ".gemini/settings.json",
    ".gemini/GEMINI.md",
    ".gemini/trustedFolders.json",
    ".gemini/commands",
    ".gemini/extensions",
    ".gemini/skills",
    ".gemini/antigravity-cli/settings.json",
    ".gemini/antigravity-cli/bin",
    ".gemini/antigravity-cli/openchef/settings.json",
    ".gemini/antigravity-cli/openchef-confined/settings.json",
];
/// agy's session state: plans and artifacts (`brain`, m1-findings `m18-plan`) and
/// conversations.
/// OpenCode's data, state and cache (its sessions, logins, logs and snapshots). Its
/// configuration (`~/.config/opencode`: settings, plugins and their packages, which run
/// in every later session) stays read-only, outside `writable`.
const OPENCODE_STATE: &[&str] = &[
    ".local/share/opencode",
    ".local/state/opencode",
    ".cache/opencode",
];

/// What runs as code, or decides what does, in every later Cursor session: its
/// settings, folder trust, policies, hooks, bundled skills and its own install. Cursor's
/// own sandbox write-denies the same files (`~/.grok/docs/user-guide/18-sandbox.md`).
const CURSOR_PROTECTED: &[&str] = &[
    ".grok/config.toml",
    ".grok/trusted_folders.toml",
    ".grok/managed_config.toml",
    ".grok/requirements.toml",
    ".grok/sandbox.toml",
    ".grok/hooks",
    ".grok/hooks-paths",
    ".grok/bundled",
    ".grok/bundles",
    ".grok/managed-skills",
    ".grok/skills",
    ".grok/agents",
    ".grok/plugins",
    ".grok/marketplace-cache",
    ".grok/bin",
    ".grok/downloads",
    ".grok/runtime",
];

/// What Cursor CLI reads of the user's (D-107): its login, and on Windows two folders
/// whose parents it resolves before every edit, because they are on its own list of
/// protected places. When it cannot resolve one it refuses the edit. Its settings and
/// sessions are the task's own, so of `~/.cursor` only [`CURSOR_DATED_TRACKING`] is open.
const CURSOR_DATED_READABLE: &[&str] = if cfg!(windows) {
    &[
        "AppData/Roaming/Cursor/auth.json",
        "AppData/Roaming/Cursor/auth.dpapi",
        ".cursor/sandbox-policies",
        ".cache/cursor-compile-cache",
    ]
} else {
    &[".config/cursor/auth.json"]
};

/// Where Cursor CLI records which lines an agent wrote, always under the user's home. When
/// it cannot open the database there, an edit is written but its call never ends (D-107).
const CURSOR_DATED_TRACKING: &[&str] = &[".cursor/ai-tracking"];

const CURSOR_DIRS: &[&str] = &[".grok/sessions", ".grok/logs"];

const AGY_DIRS: &[&str] = &[
    ".gemini/antigravity-cli/brain",
    ".gemini/antigravity-cli/conversations",
    ".gemini/antigravity-cli/openchef-confined/cache",
    ".gemini/antigravity-cli/openchef-confined/log",
];

/// `rel` paths under `home`.
fn under(home: &Path, rel: &[&str]) -> Vec<PathBuf> {
    rel.iter().map(|r| home.join(r)).collect()
}

/// The state an agent CLI writes for its sessions and logins, and the files in it that
/// stay read-only. `uid` names Claude's per-user temp directory. The state homes are
/// those S1 and S3 §A.5 found each CLI needs; the protected paths are those that define
/// commands, hooks, MCP servers, rules or instructions.
///
/// On Windows Claude uses the session's private `TEMP` instead of a per-user temp
/// directory.
///
/// Known gap: `~/.claude.json` stays writable. Claude Code rewrites that one file during
/// a session, and it holds both its state and user-scope MCP servers, so it cannot be
/// split.
#[must_use]
pub fn agent_state(cli: AgentCli, home: &Path, uid: u32) -> AgentState {
    match cli {
        AgentCli::Claude => {
            let mut writable = vec![home.join(".claude"), home.join(".claude.json")];
            if !cfg!(windows) {
                let tmp = if cfg!(target_os = "macos") {
                    "/private/tmp"
                } else {
                    "/tmp"
                };
                writable.push(PathBuf::from(tmp).join(format!("claude-{uid}")));
            }
            AgentState {
                writable,
                protected: under(home, CLAUDE_PROTECTED),
                dirs: under(home, CLAUDE_DIRS),
                readable: Vec::new(),
            }
        }
        AgentCli::Codex => {
            let mut writable = vec![home.join(".codex")];
            if cfg!(windows) {
                // Codex gives its login file a DACL of its own, which the directory's
                // inherited ACE does not reach (S3 D.12), so it gets an ACE itself.
                writable.push(home.join(".codex").join("auth.json"));
            }
            AgentState {
                writable,
                protected: under(home, CODEX_PROTECTED),
                dirs: under(home, CODEX_DIRS),
                readable: Vec::new(),
            }
        }
        AgentCli::Agy => AgentState {
            writable: vec![home.join(".gemini")],
            protected: under(home, AGY_PROTECTED),
            dirs: under(home, AGY_DIRS),
            readable: Vec::new(),
        },
        AgentCli::Cursor => AgentState {
            writable: vec![home.join(".grok")],
            protected: under(home, CURSOR_PROTECTED),
            dirs: under(home, CURSOR_DIRS),
            readable: Vec::new(),
        },
        AgentCli::OpenCode => AgentState {
            writable: under(home, OPENCODE_STATE),
            protected: Vec::new(),
            dirs: under(home, OPENCODE_STATE)
                .into_iter()
                .chain([home.join(".config").join("opencode")])
                .collect(),
            readable: vec![home.join(".config").join("opencode")],
        },
        AgentCli::CursorDated => AgentState {
            writable: under(home, CURSOR_DATED_TRACKING),
            protected: Vec::new(),
            dirs: under(home, CURSOR_DATED_TRACKING),
            readable: under(home, CURSOR_DATED_READABLE),
        },
    }
}

/// Variables an agent CLI needs to find its state inside the sandbox. On Windows the
/// profile known-folder lookup fails in an `AppContainer`, so Codex is told where its
/// home is (S3 D.12 item 7). OpenCode and Cursor CLI run their commands in `SHELL`, which
/// they find as Git Bash, and Git Bash cannot start in an `AppContainer`, so they are
/// given PowerShell (#505). Elsewhere nothing is needed.
#[must_use]
pub fn agent_env(cli: AgentCli, home: &Path) -> Vec<(String, String)> {
    match cli {
        AgentCli::Codex if cfg!(windows) => vec![
            (
                "CODEX_HOME".to_owned(),
                home.join(".codex").to_string_lossy().into_owned(),
            ),
            ("HOME".to_owned(), home.to_string_lossy().into_owned()),
        ],
        AgentCli::OpenCode | AgentCli::CursorDated if cfg!(windows) => {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
            vec![(
                "SHELL".to_owned(),
                format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"),
            )]
        }
        AgentCli::Claude
        | AgentCli::Codex
        | AgentCli::Agy
        | AgentCli::OpenCode
        | AgentCli::Cursor
        | AgentCli::CursorDated => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{AgentCli, Policy, agent_env, agent_state};

    #[test]
    fn canonical_resolves_and_refuses_relative() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap_or_else(|e| panic!("{e}"));
        let p = Policy {
            home: dir.path().to_path_buf(),
            writable: vec![real.clone(), real.join("not-yet"), real.clone()],
            readable: Vec::new(),
            private: Vec::new(),
            protected: Vec::new(),
        };
        let c = p.canonical().unwrap_or_else(|e| panic!("{e}"));
        let real = std::fs::canonicalize(&real).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            c.writable,
            [real.clone(), real.join("not-yet")],
            "deduplicated"
        );
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&real, &link).unwrap_or_else(|e| panic!("{e}"));
            let c = Policy {
                writable: vec![link],
                ..p.clone()
            }
            .canonical()
            .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(c.writable, [real], "symlinks resolve to their target");
        }
        let bad = Policy {
            readable: vec![PathBuf::from("rel")],
            ..p
        };
        assert!(bad.canonical().is_err());
    }

    #[test]
    fn agent_state_paths() {
        let home = Path::new("/h");
        let claude = agent_state(AgentCli::Claude, home, 501);
        assert!(claude.writable.contains(&home.join(".claude.json")));
        // Claude's Unix temp directory; on Windows it uses the private TEMP.
        assert_eq!(
            claude.writable.iter().any(|p| p.ends_with("claude-501")),
            !cfg!(windows)
        );
        let codex = agent_state(AgentCli::Codex, home, 0).writable;
        assert_eq!(codex[0], home.join(".codex"));
        assert_eq!(
            codex.contains(&home.join(".codex/auth.json")),
            cfg!(windows)
        );
        assert_eq!(
            agent_state(AgentCli::Agy, home, 0).writable,
            [home.join(".gemini")]
        );
        assert!(Policy::toolchains(home).contains(&home.join(".rustup")));
        assert_eq!(
            Policy::toolchains(home).contains(&home.join("AppData/Roaming/npm")),
            cfg!(windows)
        );
    }

    #[test]
    fn agent_env_tells_codex_its_home_on_windows() {
        let home = Path::new("/h");
        let env = agent_env(AgentCli::Codex, home);
        let codex = home.join(".codex").to_string_lossy().into_owned();
        assert_eq!(
            env.contains(&("CODEX_HOME".to_owned(), codex)),
            cfg!(windows)
        );
        assert_eq!(agent_env(AgentCli::Claude, home).len(), 0);
    }

    /// Git Bash cannot start in an `AppContainer`, so OpenCode's shell is PowerShell
    /// there (#505); elsewhere OpenCode keeps the user's shell.
    #[cfg(windows)]
    #[test]
    fn agent_env_gives_opencode_powershell_on_windows() {
        let env = agent_env(AgentCli::OpenCode, Path::new("/h"));
        let shell = env.iter().find(|(k, _)| k == "SHELL").map(|(_, v)| v);
        assert!(
            shell.is_some_and(|s| s.ends_with(r"System32\WindowsPowerShell\v1.0\powershell.exe")),
            "{env:?}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn agent_env_leaves_opencode_shell_alone_off_windows() {
        assert_eq!(agent_env(AgentCli::OpenCode, Path::new("/h")), Vec::new());
    }

    /// What makes an unconfined CLI run a command stays read-only inside its writable
    /// state home, and the session directories are writable.
    #[test]
    fn agent_config_that_runs_commands_is_protected() {
        let home = Path::new("/h");
        let cases = [
            (
                AgentCli::Claude,
                &[
                    ".claude/settings.json",
                    ".claude/settings.local.json",
                    ".claude/hooks",
                    ".claude/agents",
                    ".claude/commands",
                    ".claude/plugins",
                    ".claude/skills",
                ][..],
                &[
                    ".claude/projects",
                    ".claude/todos",
                    ".claude/shell-snapshots",
                    ".claude/statsig",
                ][..],
            ),
            (
                AgentCli::Codex,
                &[
                    ".codex/config.toml",
                    ".codex/rules",
                    ".codex/skills",
                    ".codex/plugins",
                ][..],
                &[".codex/sessions"][..],
            ),
            (
                AgentCli::Agy,
                &[
                    ".gemini/settings.json",
                    ".gemini/antigravity-cli/openchef/settings.json",
                ][..],
                &[".gemini/antigravity-cli/brain"][..],
            ),
        ];
        for (cli, protected, dirs) in cases {
            let s = agent_state(cli, home, 0);
            for rel in protected {
                assert!(
                    s.protected.contains(&home.join(rel)),
                    "{cli:?}: {rel} not protected"
                );
            }
            for rel in dirs {
                assert!(s.dirs.contains(&home.join(rel)), "{cli:?}: no {rel}");
            }
            for p in s.protected.iter().chain(&s.dirs) {
                assert!(
                    s.writable.iter().any(|w| p.starts_with(w)),
                    "{} outside the state",
                    p.display()
                );
            }
            for d in &s.dirs {
                assert!(
                    !s.protected
                        .iter()
                        .any(|p| d.starts_with(p) || p.starts_with(d)),
                    "{} overlaps",
                    d.display()
                );
            }
        }
    }

    /// #478: OpenCode reads its settings at start; they are granted read-only, outside
    /// its writable state, and made when missing.
    #[test]
    fn opencode_reads_its_config_read_only() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path();
        let s = agent_state(AgentCli::OpenCode, home, 0);
        let config = home.join(".config").join("opencode");
        assert_eq!(s.readable, vec![config.clone()]);
        assert!(!s.writable.iter().any(|w| config.starts_with(w)));
        s.prepare().unwrap_or_else(|e| panic!("{e}"));
        assert!(config.is_dir());
    }

    /// D-107: Cursor CLI writes nothing of the user's, reads its login, and preparing a
    /// session makes no folder or file in the home.
    #[test]
    fn cursor_cli_reads_its_login_and_writes_its_edit_tracking() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let s = agent_state(AgentCli::CursorDated, dir.path(), 0);
        let tracking = dir.path().join(".cursor/ai-tracking");
        assert_eq!(s.writable, std::slice::from_ref(&tracking));
        assert!(
            s.readable
                .iter()
                .any(|p| p.file_name().is_some_and(|n| n == "auth.json")),
            "{s:?}"
        );
        assert!(
            !s.readable.contains(&dir.path().join(".cursor")),
            "its MCP servers may hold secrets"
        );
        s.prepare().unwrap_or_else(|e| panic!("{e}"));
        assert!(tracking.is_dir());
    }

    /// #290: before a session the state home gets its session directories and an empty
    /// `-wal` and `-shm` next to each database in a read-only directory; existing
    /// journals and databases in writable entries are left alone.
    #[test]
    fn prepare_makes_dirs_and_sqlite_journals() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path();
        let codex = home.join(".codex");
        std::fs::create_dir_all(codex.join("cache")).unwrap_or_else(|e| panic!("{e}"));
        for (f, text) in [
            ("state_5.sqlite", "db"),
            ("state_5.sqlite-wal", "kept"),
            ("goals_1.sqlite", "db"),
            ("notes.txt", "x"),
            ("cache/inner.sqlite", "db"),
        ] {
            std::fs::write(codex.join(f), text).unwrap_or_else(|e| panic!("{e}"));
        }
        let s = agent_state(AgentCli::Codex, home, 0);
        s.prepare().unwrap_or_else(|e| panic!("{e}"));
        for d in &s.dirs {
            assert!(d.is_dir(), "{} not made", d.display());
        }
        let read = |f: &str| std::fs::read_to_string(codex.join(f)).ok();
        assert_eq!(read("state_5.sqlite-wal").as_deref(), Some("kept"));
        for made in [
            "state_5.sqlite-shm",
            "goals_1.sqlite-wal",
            "goals_1.sqlite-shm",
        ] {
            assert_eq!(read(made).as_deref(), Some(""), "{made}");
        }
        for not in ["notes.txt-wal", "cache/inner.sqlite-wal"] {
            assert!(read(not).is_none(), "{not} made");
        }
        s.prepare().unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(read("state_5.sqlite-wal").as_deref(), Some("kept"), "again");
    }

    /// A protected symbolic link stays protected as a link and through its target.
    #[cfg(unix)]
    #[test]
    fn protected_links_are_protected_both_ways() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let real = std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(real.join("target.json"), "{}").unwrap_or_else(|e| panic!("{e}"));
        let link = real.join("settings.json");
        std::os::unix::fs::symlink(real.join("target.json"), &link)
            .unwrap_or_else(|e| panic!("{e}"));
        let c = Policy {
            home: real.clone(),
            protected: vec![link.clone()],
            ..Policy::default()
        }
        .canonical()
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(c.protected, [link, real.join("target.json")]);
    }
}
