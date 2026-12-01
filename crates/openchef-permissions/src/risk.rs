//! Risk classes for unattended tasks (§21.2, D-044): what OpenChef may approve on its
//! own while the user is away (`routine`) and what waits for them (`critical`). The
//! classification is deterministic and fails closed: anything it does not model is
//! critical. It only ever runs on requests the evaluator would `ask` about, so deny
//! rules and invariants have already decided first.

use std::path::{Path, PathBuf};

use crate::rule::{is_edit, is_read};
use crate::shell::{Simple, split};
use crate::{Error, Request, Rule, pathguard};

/// How risky a request is for a task nobody is watching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Risk {
    /// OpenChef approves it and records the approval.
    Routine,
    /// Deferred to the user.
    Critical,
}

impl Risk {
    /// `routine` or `critical`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::Critical => "critical",
        }
    }
}

impl std::fmt::Display for Risk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A class and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified {
    /// The class.
    pub risk: Risk,
    /// Shown in the deferred queue and the report.
    pub reason: String,
}

impl Classified {
    fn routine(reason: impl Into<String>) -> Self {
        Self {
            risk: Risk::Routine,
            reason: reason.into(),
        }
    }

    fn critical(reason: impl Into<String>) -> Self {
        Self {
            risk: Risk::Critical,
            reason: reason.into(),
        }
    }
}

/// The user's `[unattended]` overrides, in permission rule syntax (§9.1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Classes {
    /// Requests OpenChef may approve in addition to the built-in routine ones.
    pub routine: Vec<Rule>,
    /// Requests always deferred; they win over `routine`.
    pub critical: Vec<Rule>,
}

impl Classes {
    /// Parses rule strings.
    ///
    /// # Errors
    ///
    /// [`Error::BadRule`] for the first malformed rule.
    pub fn parse(routine: &[String], critical: &[String]) -> Result<Self, Error> {
        let parse = |rules: &[String]| {
            rules
                .iter()
                .map(|r| Rule::parse(r))
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(Self {
            routine: parse(routine)?,
            critical: parse(critical)?,
        })
    }
}

/// Classifies requests for one workspace.
#[derive(Debug, Clone)]
pub struct Classifier {
    classes: Classes,
    workspace: PathBuf,
    home: PathBuf,
}

/// Build, test, lint and format commands: a program and the subcommands allowed as
/// its first word (empty: any arguments).
const BUILD_TOOLS: &[(&str, &[&str])] = &[
    (
        "cargo",
        &["build", "test", "check", "clippy", "fmt", "nextest", "doc"],
    ),
    ("npm", &["test", "run"]),
    ("pnpm", &["test", "run"]),
    ("yarn", &["test", "run"]),
    ("go", &["build", "test", "vet", "fmt"]),
    ("pytest", &[]),
    ("ruff", &[]),
    ("tsc", &[]),
    ("eslint", &[]),
    ("prettier", &[]),
];

/// Git subcommands that only read.
const GIT_READ: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "ls-files",
    "blame",
];

/// File utilities whose operands must all be inside the workspace.
const FILE_UTILS: &[&str] = &[
    "ls", "cat", "head", "tail", "wc", "grep", "rg", "find", "sed", "mkdir", "touch", "cp", "mv",
    "rm", "pwd", "echo",
];

/// `find` actions that run commands or write files.
const FIND_ACTIONS: &[&str] = &[
    "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls",
];

impl Classifier {
    /// A classifier for agents working in `workspace` (absolute); `home` resolves `~/`.
    ///
    /// # Errors
    ///
    /// [`Error::Workspace`] for a relative workspace.
    pub fn new(classes: Classes, workspace: &Path, home: &Path) -> Result<Self, Error> {
        if !workspace.is_absolute() {
            return Err(Error::Workspace(workspace.to_path_buf()));
        }
        Ok(Self {
            classes,
            workspace: workspace.to_path_buf(),
            home: home.to_path_buf(),
        })
    }

    /// Classifies one request.
    #[must_use]
    pub fn classify(&self, req: &Request) -> Classified {
        if req.tool == "Bash" {
            return self.bash(req.command.as_deref().unwrap_or(""));
        }
        if is_edit(&req.tool) || is_read(&req.tool) {
            return self.files(&req.tool, &req.paths);
        }
        self.other(req)
    }

    /// A command line is routine only when every simple command is.
    fn bash(&self, command: &str) -> Classified {
        let cmds = match split(command) {
            Ok(c) => c,
            Err(e) => return Classified::critical(format!("the command could not be parsed: {e}")),
        };
        if cmds.is_empty() {
            return Classified::critical("the command runs nothing recognizable");
        }
        for s in &cmds {
            let c = self.simple(s);
            if c.risk == Risk::Critical {
                return c;
            }
        }
        Classified::routine("every command is routine")
    }

    fn simple(&self, s: &Simple) -> Classified {
        let line = s.line();
        let matches = |r: &Rule| r.matches_tool("Bash") && r.matches_command(s);
        if let Some(r) = self.classes.critical.iter().find(|r| matches(r)) {
            return Classified::critical(format!("{line:?} is critical by {}", r.raw));
        }
        for p in s.writes.iter().chain(&s.reads) {
            if !self.inside(p) {
                return Classified::critical(format!("{line:?} uses {p} outside the workspace"));
            }
        }
        if let Some(r) = self.classes.routine.iter().find(|r| matches(r)) {
            return Classified::routine(format!("{line:?} is routine by {}", r.raw));
        }
        if s.dynamic {
            return Classified::critical(format!("{line:?} is only known at run time"));
        }
        match builtin(s, |p| self.inside(p)) {
            Ok(()) => Classified::routine(format!("{line:?} is a routine command")),
            Err(why) => Classified::critical(format!("{line:?} {why}")),
        }
    }

    /// File tools: routine when every path is inside the workspace.
    fn files(&self, tool: &str, paths: &[PathBuf]) -> Classified {
        if paths.is_empty() {
            return Classified::critical("the request names no file");
        }
        let abs: Vec<PathBuf> = paths
            .iter()
            .map(|p| self.abs(&p.to_string_lossy()))
            .collect();
        let rule = |r: &Rule, p: &Path| {
            r.matches_tool(tool) && r.matches_path(p, &self.workspace, &self.home)
        };
        for p in &abs {
            if let Some(r) = self.classes.critical.iter().find(|r| rule(r, p)) {
                return Classified::critical(format!("{} is critical by {}", p.display(), r.raw));
            }
        }
        if let Some(r) = self
            .classes
            .routine
            .iter()
            .find(|r| abs.iter().all(|p| rule(r, p)))
        {
            return Classified::routine(format!("{tool} is routine by {}", r.raw));
        }
        for p in &abs {
            if !self.inside_path(p) {
                return Classified::critical(format!("{} is outside the workspace", p.display()));
            }
        }
        Classified::routine(format!("{tool} inside the workspace"))
    }

    /// Network, MCP and every other tool: critical unless a user rule says routine.
    fn other(&self, req: &Request) -> Classified {
        let matches = |r: &Rule| {
            r.matches_tool(&req.tool)
                && match req.url.as_deref() {
                    Some(url) => r.matches_url(url),
                    None => r.specifier.is_empty(),
                }
        };
        if let Some(r) = self.classes.critical.iter().find(|r| matches(r)) {
            return Classified::critical(format!("{} is critical by {}", req.tool, r.raw));
        }
        if let Some(r) = self.classes.routine.iter().find(|r| matches(r)) {
            return Classified::routine(format!("{} is routine by {}", req.tool, r.raw));
        }
        let why = match req.tool.as_str() {
            "WebFetch" | "WebSearch" => "reaches the network",
            t if t.starts_with("mcp__") => "is an MCP tool",
            _ => "is not a routine tool",
        };
        Classified::critical(format!("{} {why}", req.tool))
    }

    /// A path a command names, made absolute.
    fn abs(&self, p: &str) -> PathBuf {
        if let Some(rest) = p.strip_prefix("~/") {
            return self.home.join(rest);
        }
        if p == "~" {
            return self.home.clone();
        }
        let path = Path::new(p);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.workspace.join(path)
        }
    }

    fn inside(&self, p: &str) -> bool {
        self.inside_path(&self.abs(p))
    }

    /// Whether `p` really is inside the workspace, symlinks resolved; a path that cannot
    /// be resolved counts as outside.
    fn inside_path(&self, p: &Path) -> bool {
        pathguard::is_within(&self.workspace, p).unwrap_or(false)
    }
}

/// Whether a known simple command is routine; `Err` says why not.
fn builtin(s: &Simple, inside: impl Fn(&str) -> bool) -> Result<(), String> {
    let Some((program, args)) = s.args.split_first() else {
        return Err("runs nothing".into());
    };
    let program = program.as_str();
    if let Some((_, subs)) = BUILD_TOOLS.iter().find(|(p, _)| *p == program) {
        return build_tool(subs, args);
    }
    match program {
        "make" => {
            if args.iter().any(|a| a.contains("install")) {
                return Err("installs".into());
            }
            Ok(())
        }
        "git" => git(args),
        p if FILE_UTILS.contains(&p) => file_util(p, args, inside),
        _ => Err("is not a routine command".into()),
    }
}

fn build_tool(subs: &[&str], args: &[String]) -> Result<(), String> {
    if subs.is_empty() {
        return Ok(());
    }
    // `cargo +nightly test`: a toolchain selector before the subcommand.
    let first = args.iter().find(|a| !a.starts_with('+'));
    match first {
        Some(a) if subs.contains(&a.as_str()) => Ok(()),
        _ => Err("is not a build, test, lint or format command".into()),
    }
}

fn git(args: &[String]) -> Result<(), String> {
    let Some(sub) = args.first() else {
        return Err("is not read-only git".into());
    };
    // `git diff --output=f` writes a file anywhere.
    if args.iter().any(|a| a.starts_with("--output")) {
        return Err("writes a file".into());
    }
    if GIT_READ.contains(&sub.as_str()) || (sub == "branch" && args.len() == 1) {
        return Ok(());
    }
    if sub == "branch" && args.get(1).is_some_and(|a| a == "--show-current") && args.len() == 2 {
        return Ok(());
    }
    Err("is not read-only git".into())
}

/// A short-option cluster (`-rf`) that contains `flag`.
fn has_short(args: &[String], flag: char) -> bool {
    args.iter().any(|a| {
        !a.starts_with("--")
            && a.strip_prefix('-')
                .is_some_and(|short| short.contains(flag))
    })
}

fn file_util(program: &str, args: &[String], inside: impl Fn(&str) -> bool) -> Result<(), String> {
    match program {
        "find" => {
            if let Some(a) = args.iter().find(|a| FIND_ACTIONS.contains(&a.as_str())) {
                return Err(format!("runs or writes through {a}"));
            }
            // Only the starting points are paths; `-name '*.rs'` and the like are patterns.
            let starts = args
                .iter()
                .position(|a| a.starts_with('-') || a == "(" || a == "!")
                .unwrap_or(args.len());
            return operands_inside(&args[..starts], inside);
        }
        "sed" => return sed(args, inside),
        "rg" => {
            if args.iter().any(|a| a.starts_with("--pre")) {
                return Err("runs a preprocessor command".into());
            }
        }
        "rm" => {
            if has_short(args, 'r')
                || has_short(args, 'R')
                || args.iter().any(|a| a == "--recursive")
            {
                return Err("deletes recursively".into());
            }
        }
        "echo" | "pwd" => return Ok(()),
        _ => {}
    }
    operands_inside(args, inside)
}

/// `sed` only prints: `sed -n 'N,Mp' file…`. Editing in place and the `w`/`e` commands
/// would write files or run commands, so anything else is critical.
fn sed(args: &[String], inside: impl Fn(&str) -> bool) -> Result<(), String> {
    let mut script = None;
    let mut files = Vec::new();
    for a in args {
        match a.as_str() {
            "-n" | "--quiet" | "--silent" => {}
            s if s.starts_with('-') => return Err(format!("uses option {s}")),
            s if script.is_none() => script = Some(s),
            s => files.push(s.to_owned()),
        }
    }
    let printing = script.is_some_and(|s| {
        let range = s.strip_suffix('p').unwrap_or("x");
        !range.is_empty()
            && range
                .split(',')
                .all(|n| n == "$" || (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    });
    if !printing {
        return Err("is not a print-only sed".into());
    }
    operands_inside(&files, inside)
}

/// Every operand that is not an option is a path inside the workspace.
fn operands_inside(args: &[String], inside: impl Fn(&str) -> bool) -> Result<(), String> {
    for a in args.iter().filter(|a| !a.starts_with('-')) {
        if !inside(a) {
            return Err(format!("names {a} outside the workspace"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Env {
        _dir: tempfile::TempDir,
        ws: PathBuf,
        home: PathBuf,
    }

    fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let ws = root.join("ws");
        let home = root.join("home");
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        Env {
            _dir: dir,
            ws,
            home,
        }
    }

    fn classifier(e: &Env, routine: &[&str], critical: &[&str]) -> Classifier {
        let own = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let classes = Classes::parse(&own(routine), &own(critical)).unwrap();
        Classifier::new(classes, &e.ws, &e.home).unwrap()
    }

    fn bash(c: &Classifier, cmd: &str) -> Risk {
        c.classify(&Request {
            tool: "Bash".into(),
            command: Some(cmd.into()),
            ..Request::default()
        })
        .risk
    }

    fn tool(c: &Classifier, tool: &str, paths: &[PathBuf]) -> Risk {
        c.classify(&Request {
            tool: tool.into(),
            paths: paths.to_vec(),
            ..Request::default()
        })
        .risk
    }

    #[test]
    fn builtin_routine_commands() {
        let e = env();
        let c = classifier(&e, &[], &[]);
        for cmd in [
            "cargo build",
            "cargo +nightly test -p x",
            "cargo clippy --workspace -- -D warnings",
            "cargo fmt --all --check",
            "cargo nextest run",
            "npm test",
            "pnpm run build",
            "yarn run lint",
            "go test ./...",
            "go vet ./...",
            "pytest -q tests",
            "ruff check .",
            "tsc --noEmit",
            "eslint src",
            "prettier --check src",
            "make",
            "make test",
            "git status",
            "git diff HEAD~1",
            "git log --oneline -5",
            "git show HEAD",
            "git rev-parse HEAD",
            "git ls-files",
            "git blame src/main.rs",
            "git branch",
            "git branch --show-current",
            "ls -la src",
            "cat src/main.rs",
            "head -n 5 README.md",
            "wc -l src/a.rs src/b.rs",
            "grep -rn foo src",
            "rg foo",
            "find src -name '*.rs'",
            "sed -n '1,20p' src/main.rs",
            "sed -n 5p src/main.rs",
            "mkdir -p build/out",
            "touch src/new.rs",
            "cp src/a.rs src/b.rs",
            "mv src/a.rs src/c.rs",
            "rm src/old.rs",
            "rm -f src/old.rs",
            "pwd",
            "echo done",
            "cargo test && git status",
            "cargo build 2>&1 | tail -5",
            "cargo test > out.txt",
        ] {
            assert_eq!(bash(&c, cmd), Risk::Routine, "{cmd}");
        }
    }

    #[test]
    fn builtin_critical_commands() {
        let e = env();
        let c = classifier(&e, &[], &[]);
        for cmd in [
            "curl https://example.com",
            "wget https://example.com",
            "ssh host",
            "scp a host:b",
            "git push",
            "git fetch",
            "git pull",
            "git clone https://x",
            "git commit -m x",
            "git branch -D x",
            "git diff --output=/tmp/x",
            "npm install",
            "npm i left-pad",
            "pnpm add x",
            "cargo add serde",
            "cargo install ripgrep",
            "cargo run",
            "pip install x",
            "brew install x",
            "make install",
            "sudo ls",
            "su root",
            "chmod +x a",
            "chown me a",
            "env",
            "printenv",
            "export X=1",
            "rm -rf build",
            "rm -r build",
            "rm --recursive build",
            "rm -fR build",
            "cat /etc/passwd",
            "cat ~/.ssh/id_rsa",
            "cat ../other/secret",
            "cp src/a.rs /tmp/a.rs",
            "find . -delete",
            "find .. -name '*.rs'",
            "find . -exec rm {} ;",
            "find . -fprint /tmp/x",
            "sed -i s/a/b/ src/a.rs",
            "sed s/a/b/w/tmp/x src/a.rs",
            "sed -n '1p;e date' src/a.rs",
            "rg --pre=sh foo",
            "python script.py",
            "node -e 'x'",
            "bash -c 'curl x'",
            "cargo test; curl https://x",
            "cargo test | sh",
            "echo x > /tmp/out",
            "cat < ~/.aws/credentials",
            "ls $HOME",
            "if then fi (",
            "",
            "/usr/bin/curl x",
        ] {
            assert_eq!(bash(&c, cmd), Risk::Critical, "{cmd}");
        }
    }

    #[test]
    fn files_inside_are_routine_outside_critical() {
        let e = env();
        let c = classifier(&e, &[], &[]);
        assert_eq!(tool(&c, "Read", &[e.ws.join("src/a.rs")]), Risk::Routine);
        assert_eq!(tool(&c, "Edit", &["src/a.rs".into()]), Risk::Routine);
        assert_eq!(tool(&c, "Write", &[e.ws.join("new.txt")]), Risk::Routine);
        assert_eq!(tool(&c, "Grep", std::slice::from_ref(&e.ws)), Risk::Routine);
        assert_eq!(tool(&c, "Edit", &[e.home.join(".zshrc")]), Risk::Critical);
        assert_eq!(tool(&c, "Read", &[e.ws.join("../home/x")]), Risk::Critical);
        assert_eq!(tool(&c, "Read", &["~/.ssh/id_rsa".into()]), Risk::Critical);
        assert_eq!(tool(&c, "Edit", &[]), Risk::Critical);
        assert_eq!(
            tool(&c, "Edit", &[e.ws.join("a"), e.home.join("b")]),
            Risk::Critical,
            "one path outside makes the request critical"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_workspace_is_critical() {
        let e = env();
        std::os::unix::fs::symlink(&e.home, e.ws.join("vendor")).unwrap();
        let c = classifier(&e, &[], &[]);
        assert_eq!(tool(&c, "Edit", &[e.ws.join("vendor/x")]), Risk::Critical);
        assert_eq!(bash(&c, "cat vendor/x"), Risk::Critical);
        assert_eq!(bash(&c, "echo x > vendor/x"), Risk::Critical);
    }

    #[test]
    fn other_tools_are_critical() {
        let e = env();
        let c = classifier(&e, &[], &[]);
        for t in [
            "WebFetch",
            "WebSearch",
            "mcp__github__create_issue",
            "Task",
            "",
        ] {
            assert_eq!(tool(&c, t, &[]), Risk::Critical, "{t}");
        }
    }

    #[test]
    fn user_rules_override_builtins_and_critical_wins() {
        let e = env();
        let c = classifier(
            &e,
            &[
                "Bash(docker build:*)",
                "Bash(cargo run)",
                "WebFetch(domain:docs.rs)",
                "mcp__docs",
                "Bash(npm run *)",
            ],
            &[
                "Bash(cargo test:*)",
                "Bash(npm run deploy)",
                "Edit(/secrets/**)",
            ],
        );
        assert_eq!(bash(&c, "docker build ."), Risk::Routine);
        assert_eq!(bash(&c, "cargo run"), Risk::Routine);
        assert_eq!(
            bash(&c, "cargo test"),
            Risk::Critical,
            "user critical beats built-in"
        );
        assert_eq!(bash(&c, "npm run build"), Risk::Routine);
        assert_eq!(
            bash(&c, "npm run deploy"),
            Risk::Critical,
            "both match: critical"
        );
        assert_eq!(
            bash(&c, "docker build . > /tmp/log"),
            Risk::Critical,
            "a user rule never makes an outside write routine"
        );
        assert_eq!(tool(&c, "Edit", &[e.ws.join("secrets/k")]), Risk::Critical);
        assert_eq!(tool(&c, "mcp__docs__search", &[]), Risk::Routine);
        let fetch = |url: &str| {
            c.classify(&Request {
                tool: "WebFetch".into(),
                url: Some(url.into()),
                ..Request::default()
            })
            .risk
        };
        assert_eq!(fetch("https://docs.rs/serde"), Risk::Routine);
        assert_eq!(fetch("https://evil.example"), Risk::Critical);
    }

    #[test]
    fn reasons_name_the_command() {
        let e = env();
        let c = classifier(&e, &[], &[]);
        let got = c.classify(&Request {
            tool: "Bash".into(),
            command: Some("cargo test && curl https://x".into()),
            ..Request::default()
        });
        assert_eq!(got.risk, Risk::Critical);
        assert!(got.reason.contains("curl"), "{}", got.reason);
    }

    #[test]
    fn relative_workspace_is_refused() {
        assert!(matches!(
            Classifier::new(Classes::default(), Path::new("ws"), Path::new("/h")),
            Err(Error::Workspace(_))
        ));
    }
}
