//! The evaluator (§9.2), ported from Go `internal/permissions/eval.go`: invariants,
//! then deny, ask and allow rules, then the mode's default. Deny always wins and no
//! mode overrides it.

use std::path::{Path, PathBuf};

use openchef_core::PermissionMode;
use openchef_runtime::INVARIANT_DENY_RULES;

use crate::risk::{after_cd, at_root, cd_target, git_c, is_git};
use crate::rule::{is_edit, is_read, within};
use crate::shell::{Simple, Word, quote, split};
use crate::{Error, Policy, Rule, pathguard};

/// The rule name of a command line that only reads and prints (D-056).
pub(crate) const READ_ONLY: &str = "read-only command";
/// The reason plan mode gives when it refuses anything but reading.
pub const PLAN_READ_ONLY: &str = "plan mode is read-only";

/// The evaluator's answer, from most to least permissive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Decision {
    /// Go ahead.
    Allow,
    /// A person decides.
    Ask,
    /// Refused.
    Deny,
}

impl Decision {
    /// `allow`, `ask` or `deny`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
        }
    }
}

impl std::fmt::Display for Decision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A decision and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    /// The decision.
    pub decision: Decision,
    /// The rule that decided, if any (`invariant: …` for built-ins).
    pub rule: Option<String>,
    /// Shown to the agent on deny and to the user on ask.
    pub reason: String,
}

impl Verdict {
    fn new(decision: Decision, reason: impl Into<String>) -> Self {
        Self {
            decision,
            rule: None,
            reason: reason.into(),
        }
    }

    fn by(decision: Decision, rule: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            decision,
            rule: Some(rule.into()),
            reason: reason.into(),
        }
    }

    fn allow() -> Self {
        Self::new(Decision::Allow, "")
    }
}

/// One thing an agent wants to do, in Claude Code vocabulary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// The tool (`Bash`, `Edit`, `Read`, `WebFetch`, `mcp__server__tool` …).
    pub tool: String,
    /// The shell command line, for `Bash`.
    pub command: Option<String>,
    /// The folder the command runs in, when the agent names one; else the workspace.
    pub cwd: Option<PathBuf>,
    /// The files concerned, for file tools.
    pub paths: Vec<PathBuf>,
    /// The address, for `WebFetch`.
    pub url: Option<String>,
}

/// Where an agent may work without asking (D-049).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    /// A git task: inside its worktree; edits elsewhere are refused, reads ask.
    #[default]
    Workspace,
    /// A folder task: anywhere, but system paths, and outside its folder the files that
    /// run code or hold secrets, ask.
    Anywhere,
    /// A sandboxed folder task: the sandbox bounds where it reaches, so those paths do
    /// not ask; the user's rules and the mode still do.
    Sandboxed,
}

/// Decides requests for one workspace.
#[derive(Debug, Clone)]
pub struct Evaluator {
    policy: Policy,
    scope: Scope,
    pub(crate) workspace: PathBuf,
    pub(crate) home: PathBuf,
    /// Directories no agent may read: OpenChef's own state and secrets.
    private: Vec<PathBuf>,
    /// The built-in deny rules (history-rewriting git, protected directories).
    invariant: Vec<Rule>,
    /// Where other agents work ([`Evaluator::checking`]).
    agents: Option<PathBuf>,
}

/// The worse of two verdicts; at equal decisions one backed by a rule wins.
fn worse(a: Verdict, b: Verdict) -> Verdict {
    if b.decision > a.decision || (b.decision == a.decision && a.rule.is_none() && b.rule.is_some())
    {
        b
    } else {
        a
    }
}

/// The commands of `req`'s line. Started in another folder than the workspace, the line
/// reads as if it began with `cd` there.
pub(crate) fn commands(req: &Request, workspace: &Path) -> Result<Vec<Simple>, Error> {
    let mut cmds = split(req.command.as_deref().unwrap_or(""))?;
    if let Some(dir) = req.cwd.as_deref().filter(|d| !at_root(workspace, d)) {
        cmds.insert(
            0,
            Simple {
                args: vec!["cd".to_owned(), dir.to_string_lossy().into_owned()],
                ..Simple::default()
            },
        );
    }
    Ok(cmds)
}

fn first(rules: &[Rule], matches: impl Fn(&Rule) -> bool) -> Option<&Rule> {
    rules.iter().find(|r| matches(r))
}

impl Evaluator {
    /// An evaluator for an agent working in `workspace`. `home` is the user's home,
    /// `private` lists directories agents may not read at all (e.g. `~/.openchef`).
    ///
    /// # Errors
    ///
    /// [`Error::Workspace`] for a relative workspace.
    pub fn new(
        policy: Policy,
        workspace: &Path,
        home: &Path,
        private: Vec<PathBuf>,
    ) -> Result<Self, Error> {
        if !workspace.is_absolute() {
            return Err(Error::Workspace(workspace.to_path_buf()));
        }
        let invariant = INVARIANT_DENY_RULES
            .iter()
            .map(|raw| Rule::parse(raw))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            policy,
            scope: Scope::Workspace,
            workspace: workspace.components().collect(),
            home: home.to_path_buf(),
            private,
            invariant,
            agents: None,
        })
    }

    /// The same evaluator for a task with `scope` (D-049).
    #[must_use]
    pub fn with_scope(mut self, scope: Scope) -> Self {
        self.scope = scope;
        self
    }

    /// The same evaluator for one that checks the work in `agents`, where other agents
    /// work. It reads there without a question (#509, D-170), and runs no git: an agent can
    /// rewrite its `.git` file or make a repository, whose settings name commands git runs.
    #[must_use]
    pub fn checking(mut self, agents: &Path) -> Self {
        self.agents = Some(agents.to_path_buf());
        self
    }

    /// The effective permission mode.
    #[must_use]
    pub fn mode(&self) -> PermissionMode {
        self.policy.mode
    }

    /// Decides one request.
    #[must_use]
    pub fn evaluate(&self, req: &Request) -> Verdict {
        let v = if req.tool == "Bash" {
            self.bash(req)
        } else if is_edit(&req.tool) || is_read(&req.tool) {
            self.files(&req.tool, &req.paths, Named::ByTool)
        } else {
            self.other(req)
        };
        self.apply_mode(req, v)
    }

    /// Applies the mode to what the rules said (§9.1, §9.3):
    ///
    /// - deny is final in every mode;
    /// - plan is read-only: anything but reading is denied, even if a rule allows it;
    /// - a rule's allow or ask stands, except that dontAsk refuses what needs asking;
    /// - with no rule: reads inside the workspace are allowed; edits inside it are
    ///   allowed in acceptEdits, auto and bypassPermissions and ask in manual;
    ///   everything else asks, is denied in dontAsk, and is allowed in bypass.
    fn apply_mode(&self, req: &Request, v: Verdict) -> Verdict {
        let mode = self.policy.mode;
        // A command that only reads is a read, in plan mode too (D-056).
        let read = is_read(&req.tool) || v.rule.as_deref() == Some(READ_ONLY);
        if v.decision == Decision::Deny {
            return v;
        }
        if mode == PermissionMode::Plan && !read {
            return Verdict::new(Decision::Deny, PLAN_READ_ONLY);
        }
        let refuse = |v: Verdict| Verdict {
            decision: Decision::Deny,
            rule: v.rule,
            reason: format!("{} (dontAsk mode refuses what needs asking)", v.reason),
        };
        if v.rule.is_some() {
            if v.decision == Decision::Ask && mode == PermissionMode::DontAsk {
                return refuse(v);
            }
            return v;
        }
        if mode == PermissionMode::BypassPermissions {
            return Verdict::new(Decision::Allow, "bypassPermissions");
        }
        if v.decision == Decision::Allow {
            if read {
                return v;
            }
            if is_edit(&req.tool) {
                match mode {
                    PermissionMode::AcceptEdits | PermissionMode::Auto => return v,
                    PermissionMode::Manual => {
                        return Verdict::new(
                            Decision::Ask,
                            "file changes need approval in manual mode",
                        );
                    }
                    PermissionMode::Plan
                    | PermissionMode::DontAsk
                    | PermissionMode::BypassPermissions => {}
                }
            }
        }
        if mode == PermissionMode::DontAsk {
            return refuse(v);
        }
        Verdict::new(Decision::Ask, v.reason)
    }

    /// A command line: every simple command must be allowed; any denied one denies the
    /// whole line; an unparsable line asks.
    fn bash(&self, req: &Request) -> Verdict {
        let cmds = match commands(req, &self.workspace) {
            Ok(c) => c,
            Err(e) => {
                return Verdict::new(
                    Decision::Ask,
                    format!("the command could not be parsed: {e}"),
                );
            }
        };
        if cmds.is_empty() {
            return Verdict::new(Decision::Ask, "the command runs nothing recognizable");
        }
        let mut worst = Verdict::allow();
        let mut allowed_by_rule = true;
        let mut only_reads = true;
        let mut dirs = vec![self.workspace.clone()];
        for s in &cmds {
            let step = self.in_dirs(s, &dirs);
            if let Some(dir) = cd_target(s) {
                let Some(next) = after_cd(&dirs, dir, &self.home) else {
                    return Verdict::new(Decision::Ask, "the command changes folders too often");
                };
                dirs = next;
            }
            match step {
                Step::Deny(v) => return v,
                Step::Weigh { verdict, by_rule } => {
                    allowed_by_rule &= by_rule;
                    only_reads = false;
                    worst = worse(worst, verdict);
                }
                Step::Reads(verdict) => worst = worse(worst, verdict),
            }
        }
        if worst.decision == Decision::Allow && only_reads {
            return Verdict::by(Decision::Allow, READ_ONLY, "the command only reads");
        }
        if worst.decision == Decision::Allow && allowed_by_rule {
            return Verdict::by(
                Decision::Allow,
                "allow rules",
                "every command is allowed or only reads",
            );
        }
        worst
    }

    /// `s` checked from every folder it may run in (D-084); `git -C dir` as `cd dir`
    /// followed by the git command, with the rules also seeing it as written.
    fn in_dirs(&self, s: &Simple, dirs: &[PathBuf]) -> Step {
        let all = |s: &Simple, dirs: &[PathBuf]| {
            dirs.iter()
                .map(|d| self.simple(s, d))
                .reduce(combine)
                .unwrap_or(Step::Reads(Verdict::allow()))
        };
        let Some((dir, inner)) = git_c(s) else {
            return all(s, dirs);
        };
        if let written @ Step::Deny(_) = self.simple(s, &self.workspace) {
            return written;
        }
        let cd = Simple {
            args: vec!["cd".to_owned(), dir.to_owned()],
            ..Simple::default()
        };
        let targets: Vec<PathBuf> = dirs
            .iter()
            .map(|d| pathguard::absolute(dir, d, &self.home))
            .collect();
        combine(all(&cd, dirs), all(&inner, &targets))
    }

    /// Why `s` may not run in `dir` whatever else it does: OpenChef's own rules, the
    /// user's `deny` rules, git where other agents work.
    fn refused(&self, s: &Simple, dir: &Path) -> Option<Verdict> {
        // Refusing rules also see the command as the system runs it.
        let guards = |r: &Rule| r.matches_tool("Bash") && r.guards_command(s);
        if let Some(r) = first(&self.invariant, guards) {
            return Some(Verdict::by(
                Decision::Deny,
                format!("invariant: {}", r.raw),
                format!(
                    "{:?} is reserved for OpenChef, which owns git history and refs",
                    s.line()
                ),
            ));
        }
        if let Some(r) = first(&self.policy.deny, guards) {
            return Some(Verdict::by(
                Decision::Deny,
                r.raw.clone(),
                format!("{:?} is denied by {}", s.line(), r.raw),
            ));
        }
        let agents = self.agents.as_deref().filter(|_| is_git(s))?;
        pathguard::is_within(agents, dir).unwrap_or(true).then(|| {
            Verdict::new(
                Decision::Deny,
                "git in a task's folder follows what its agent wrote there; run it in the \
                     project's folder on the task's branch, openchef/<task id>",
            )
        })
    }

    /// One simple command of a line, run in `dir`.
    fn simple(&self, s: &Simple, dir: &Path) -> Step {
        let matches = |r: &Rule| r.matches_tool("Bash") && r.matches_command(s);
        // Refusing and asking rules also see the command as the system runs it.
        let guards = |r: &Rule| r.matches_tool("Bash") && r.guards_command(s);
        if let Some(v) = self.refused(s, dir) {
            return Step::Deny(v);
        }
        let mut worst = Verdict::allow();
        let abs = |p: &str| pathguard::absolute(p, dir, &self.home);
        for w in &s.writes {
            let v = self.files("Write", &[abs(w)], Named::ByCommand);
            if v.decision == Decision::Deny {
                return Step::Deny(v);
            }
            worst = worse(worst, v);
        }
        for r in &s.reads {
            let v = self.files("Read", &[abs(r)], Named::ByCommand);
            if v.decision == Decision::Deny {
                return Step::Deny(v);
            }
            worst = worse(worst, v);
        }
        // A bare `Bash` allow rule allows every command, as in Claude Code (D-056).
        let any_command = first(&self.policy.allow, |r| {
            r.matches_tool("Bash") && r.specifier.is_empty()
        })
        .is_some();
        // An allow rule for a command says nothing about the files it names: what the
        // user refused or asks to see, and OpenChef's own files, hold with it too.
        let (reads, writes) = crate::risk::named(s);
        for (paths, tool) in [(&reads, "Read"), (&writes, "Write")] {
            for p in paths {
                let v = self.files(tool, &[abs(p)], Named::ByCommand);
                match (v.decision, v.rule.as_deref()) {
                    // Changing `.git`, `.openchef` or `.claude` by a command asks, also
                    // with "don't ask again" for that program: a hook or a permission
                    // file gives the agent more than the user allowed. Only a file tool
                    // is refused outright.
                    (Decision::Deny, Some("invariant: workspace"))
                        if !any_command && pathguard::is_protected(&self.workspace, &abs(p)) =>
                    {
                        worst = worse(worst, Verdict::new(Decision::Ask, v.reason));
                    }
                    (_, None | Some("invariant: workspace")) | (Decision::Allow, _) => {}
                    (Decision::Deny, Some(_)) => return Step::Deny(v),
                    (Decision::Ask, Some(_)) => worst = worse(worst, v),
                }
            }
        }
        if let Some(r) = first(&self.policy.ask, guards) {
            let v = Verdict::by(
                Decision::Ask,
                r.raw.clone(),
                format!("{:?} needs approval ({})", s.line(), r.raw),
            );
            return Step::Weigh {
                verdict: worse(worst, v),
                by_rule: true,
            };
        }
        if s.dynamic && !any_command {
            let why = format!("{:?} is only known at run time", s.line());
            return self.reads_matches(s, dir).unwrap_or(Step::Weigh {
                verdict: worse(worst, Verdict::new(Decision::Ask, why)),
                by_rule: false,
            });
        }
        if first(&self.policy.allow, matches).is_none() {
            let reads =
                crate::risk::read_only(s).filter(|_| !is_git(s) || at_root(&self.workspace, dir));
            if let Some(reads) = reads {
                // Reading and printing never asks (D-056); the files it names still do
                // when they are outside the workspace or denied.
                for r in &reads {
                    let v = self.files("Read", &[abs(r)], Named::ByCommand);
                    if v.decision == Decision::Deny {
                        return Step::Deny(v);
                    }
                    worst = worse(worst, v);
                }
                return Step::Reads(worst);
            }
            let v = Verdict::new(Decision::Ask, format!("no rule allows {:?}", s.line()));
            return Step::Weigh {
                verdict: worse(worst, v),
                by_rule: false,
            };
        }
        Step::Weigh {
            verdict: worst,
            by_rule: true,
        }
    }

    /// The verdict on a command with file patterns when all it does is read what they
    /// match in `dir` now (D-148); `None` when it does more or that cannot be told.
    fn reads_matches(&self, s: &Simple, dir: &Path) -> Option<Step> {
        let (mut args, mut matched) = (Vec::new(), Vec::new());
        let ours = |folder: &Path| {
            pathguard::is_within(&self.workspace, folder).unwrap_or(false) || self.in_agents(folder)
        };
        for w in &s.globbed {
            match w {
                Word::Plain(a) => args.push(a.clone()),
                Word::Pattern(p) => {
                    let files = crate::glob::expand(p, dir, ours)?;
                    if files.is_empty() {
                        args.push(p.clone()); // the shell leaves it as it is
                    }
                    args.extend(files.iter().cloned());
                    matched.extend(files);
                }
            }
        }
        // Split again as the shell gets it, so nothing that looks at the words is skipped.
        let line: Vec<String> = args.iter().map(|a| quote(a)).collect();
        let Ok([known]) = <[Simple; 1]>::try_from(split(&line.join(" ")).ok()?) else {
            return None;
        };
        let known = Simple {
            writes: s.writes.clone(),
            reads: s.reads.clone(),
            ..known
        };
        // A name can be an option (`-o…`), a program for sed or the file uniq writes:
        // each has to be one of the files read.
        let reads = crate::risk::read_only(&known).filter(|_| !is_git(&known))?;
        if known.args != args || !matched.iter().all(|m| reads.contains(m)) {
            return None;
        }
        Some(match self.simple(&known, dir) {
            // Perhaps only a shell that matches hidden files reads the refused one.
            Step::Deny(verdict) => Step::Weigh {
                verdict: Verdict {
                    decision: Decision::Ask,
                    ..verdict
                },
                by_rule: false,
            },
            read @ (Step::Weigh { .. } | Step::Reads(_)) => read,
        })
    }

    /// Whether `p` leads into the folder where other agents work.
    fn in_agents(&self, p: &Path) -> bool {
        self.agents
            .as_deref()
            .is_some_and(|agents| pathguard::is_within(agents, p).unwrap_or(false))
    }

    /// A path a command names, made absolute.
    fn abs(&self, p: &str) -> PathBuf {
        pathguard::absolute(p, &self.workspace, &self.home)
    }

    /// Why a folder task asks about a path despite working anywhere (D-049): the
    /// operating system's files, and outside its folder the files that run code or hold
    /// secrets.
    fn guarded(&self, resolved: &Path, given: &Path, inside: bool) -> Option<&'static str> {
        let any = |f: &dyn Fn(&Path) -> bool| f(resolved) || f(given);
        if any(&|p| crate::system::is_system(p, &self.home)) {
            return Some("a system path");
        }
        if !inside && any(&|p| crate::system::is_sensitive(p, &self.home)) {
            return Some("outside the folder and runs code or holds secrets");
        }
        None
    }

    fn private(&self, p: &Path) -> bool {
        self.private.iter().any(|dir| pathguard::is_below(dir, p))
    }

    /// Whether `p` is a folder that holds OpenChef's own files (the home folder, `/`):
    /// a recursive read of it reaches them although it names none of them.
    fn holds_private(&self, p: &Path) -> bool {
        self.private.iter().any(|dir| pathguard::is_below(p, dir))
    }

    /// File tools on their paths: invariants, then rules; inside the workspace reads are
    /// allowed and edits follow the mode.
    fn files(&self, tool: &str, paths: &[PathBuf], by: Named) -> Verdict {
        if paths.is_empty() {
            return Verdict::new(Decision::Ask, "the request names no file");
        }
        let mut worst = Verdict::allow();
        for raw in paths {
            match self.file(tool, raw, by) {
                Err(v) => return v,
                Ok(v) => worst = worse(worst, v),
            }
        }
        worst
    }

    /// One path; `Err` ends the request: a deny, or the ask for a path that cannot be
    /// checked.
    fn file(&self, tool: &str, raw: &Path, by: Named) -> Result<Verdict, Verdict> {
        let given = self.abs(&raw.to_string_lossy());
        // A file tool's path that cannot be checked is refused. A command's is asked
        // (#586): our reading of a command can be wrong, and nothing runs without a yes.
        // OpenChef's own files and denied paths, as given, stay refused.
        let unchecked = |e: Error| {
            let refused = self.private(&given)
                || first(&self.policy.deny, |r| {
                    r.matches_tool(tool) && r.matches_path(&given, &self.workspace, &self.home)
                })
                .is_some();
            let decision = match by {
                Named::ByCommand if !refused => Decision::Ask,
                Named::ByCommand | Named::ByTool => Decision::Deny,
            };
            Verdict::by(
                decision,
                "invariant: workspace",
                format!("OpenChef could not check {}: {e}", given.display()),
            )
        };
        // Rules and invariants see where the path really leads: a symlink in the
        // workspace must not turn an allowed path into a way out. Deny rules also see
        // the path as given, so either spelling of a denied file is refused.
        let resolved = pathguard::resolve(Some(&self.workspace), &given).map_err(unchecked)?;
        let inside = pathguard::is_within(&self.workspace, &resolved).map_err(unchecked)?;
        if self.private(&resolved) || self.private(&given) {
            return Err(Verdict::by(
                Decision::Deny,
                "invariant: private",
                format!("OpenChef's own files are off limits: {}", given.display()),
            ));
        }
        let anywhere = self.scope != Scope::Workspace;
        if is_edit(tool)
            && (inside || !anywhere)
            && let Some(why) = pathguard::check(&self.workspace, &given).map_err(unchecked)?
        {
            return Err(Verdict::by(Decision::Deny, "invariant: workspace", why));
        }
        let matcher = |p: &Path| {
            let p = p.to_path_buf();
            move |r: &Rule| r.matches_tool(tool) && r.matches_path(&p, &self.workspace, &self.home)
        };
        // A path that leaves the workspace through a symlink inside it is judged where it
        // leads; other paths as the user's rules spell them (system links such as macOS
        // /etc -> /private/etc are not the agent's doing).
        let judged = if !within(&given, &self.workspace) || inside {
            given.clone()
        } else {
            resolved.clone()
        };
        let shown = given.display();
        for p in [&resolved, &given] {
            if let Some(r) = first(&self.policy.deny, matcher(p)) {
                return Err(Verdict::by(
                    Decision::Deny,
                    r.raw.clone(),
                    format!("{shown} is denied by {}", r.raw),
                ));
            }
        }
        if self.holds_private(&resolved) || self.holds_private(&given) {
            // Asked, never allowed by a rule, a mode or a sandbox: `ls ~` is harmless,
            // `grep -r token ~` is not, and only a person can tell them apart.
            return Ok(Verdict::by(
                Decision::Ask,
                "invariant: private",
                format!("{shown} holds OpenChef's own files"),
            ));
        }
        if let Some(r) = first(&self.policy.ask, matcher(&judged)) {
            return Ok(Verdict::by(
                Decision::Ask,
                r.raw.clone(),
                format!("{shown} needs approval ({})", r.raw),
            ));
        }
        if let Some(r) = first(&self.policy.allow, matcher(&judged)) {
            return Ok(Verdict::by(Decision::Allow, r.raw.clone(), ""));
        }
        // A link that leads out of there does not count.
        if is_read(tool) && self.in_agents(&given) {
            return Ok(Verdict::allow());
        }
        if anywhere && let Some(what) = self.guarded(&resolved, &given, inside) {
            // A sandbox bounds what the agent can reach, so these paths need no
            // question there; every other ask (the user's rules, the mode) stands.
            if self.scope == Scope::Sandboxed {
                return Ok(Verdict::new(
                    Decision::Allow,
                    format!("{shown} is {what} (the sandbox bounds this folder task)"),
                ));
            }
            return Ok(Verdict::new(Decision::Ask, format!("{shown} is {what}")));
        }
        if inside || anywhere {
            Ok(Verdict::allow())
        } else {
            Ok(Verdict::new(
                Decision::Ask,
                format!("{shown} is outside the workspace"),
            ))
        }
    }

    /// Non-file, non-shell tools (`WebFetch`, MCP …) by rules alone.
    fn other(&self, req: &Request) -> Verdict {
        let matches = |r: &Rule| {
            r.matches_tool(&req.tool)
                && if req.tool == "WebFetch" {
                    r.matches_url(req.url.as_deref().unwrap_or(""))
                } else {
                    r.specifier.is_empty()
                }
        };
        let tool = &req.tool;
        if let Some(r) = first(&self.policy.deny, matches) {
            return Verdict::by(
                Decision::Deny,
                r.raw.clone(),
                format!("{tool} is denied by {}", r.raw),
            );
        }
        if let Some(r) = first(&self.policy.ask, matches) {
            return Verdict::by(
                Decision::Ask,
                r.raw.clone(),
                format!("{tool} needs approval ({})", r.raw),
            );
        }
        if let Some(r) = first(&self.policy.allow, matches) {
            return Verdict::by(Decision::Allow, r.raw.clone(), "");
        }
        Verdict::new(Decision::Ask, format!("no rule allows {tool}"))
    }
}

/// The outcome of one simple command.
/// The stricter of one command's steps in two folders (D-084).
fn combine(first: Step, second: Step) -> Step {
    match (first, second) {
        (Step::Deny(v), _) | (_, Step::Deny(v)) => Step::Deny(v),
        (Step::Reads(one), Step::Reads(other)) => Step::Reads(worse(one, other)),
        (
            Step::Weigh {
                verdict: one,
                by_rule: one_by_rule,
            },
            Step::Weigh {
                verdict: other,
                by_rule: other_by_rule,
            },
        ) => Step::Weigh {
            verdict: worse(one, other),
            by_rule: one_by_rule && other_by_rule,
        },
        (Step::Weigh { verdict, by_rule }, Step::Reads(read))
        | (Step::Reads(read), Step::Weigh { verdict, by_rule }) => Step::Weigh {
            verdict: worse(verdict, read),
            by_rule,
        },
    }
}

/// Who names a path: a file tool, or a command that we read it from (#586).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    ByTool,
    ByCommand,
}

enum Step {
    /// Denies the whole line.
    Deny(Verdict),
    /// Joins the line's verdict; `by_rule` is false when no allow rule covered it.
    Weigh { verdict: Verdict, by_rule: bool },
    /// Only reads and prints (D-056); the verdict covers the files it names.
    Reads(Verdict),
}
