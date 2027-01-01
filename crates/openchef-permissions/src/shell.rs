//! Splits a shell command line into its simple commands (§9.2), so permission rules
//! match commands, never strings. Ported from Go `internal/permissions/shell.go` on top
//! of `brush-parser` (spike S4, D-031).
//!
//! Every simple command of a line is reported; words that expand at run time make a
//! command dynamic; opaque runners (eval, xargs, sudo …) are dynamic; wrappers (env,
//! timeout, nice …) are unwrapped; `sh -c` strings are split recursively, and so are
//! plain `powershell -Command` scripts (D-072); redirection
//! targets are file writes and reads. Anything not modelled fails closed: the line is
//! unparsable, which the evaluator turns into "ask".

use std::io::BufReader;

use brush_parser::ast::{
    AndOr, Assignment, AssignmentName, BinaryPredicate, Command, CommandPrefixOrSuffixItem,
    CompoundCommand, CompoundList, ExtendedTestExpr, IoFileRedirectKind, IoFileRedirectTarget,
    IoRedirect, Pipeline, SimpleCommand, UnaryPredicate,
};
use brush_parser::word::{WordPiece, WordPieceWithSource};
use brush_parser::{Parser, ParserOptions};

use crate::Error;

mod cmd;
mod powershell;

use powershell::WinShell;

/// One simple command of a command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Simple {
    /// The words, when they are known before run time.
    pub args: Vec<String>,
    /// Some word or the environment is only known at run time (an expansion, a glob,
    /// an opaque runner such as `eval` or `sudo`).
    pub dynamic: bool,
    /// Files the command's redirections write.
    pub writes: Vec<String>,
    /// Files the command's redirections read.
    pub reads: Vec<String>,
    /// All its words, when only file patterns (`*.rs`) keep it dynamic (D-148).
    pub globbed: Vec<Word>,
    /// Its standard input is a here-document, known as it stands (D-171).
    pub here: bool,
}

/// A word of a command with file patterns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Word {
    /// Known as it is.
    Plain(String),
    /// `*` and `?` stand for the files that match.
    Pattern(String),
}

impl Simple {
    /// The command as one line, words separated by spaces.
    #[must_use]
    pub fn line(&self) -> String {
        self.args.join(" ")
    }

    /// Known only at run time when `unsure`, whatever its file patterns match.
    fn known_later(&mut self, unsure: bool) {
        if unsure {
            self.dynamic = true;
            self.globbed.clear();
        }
    }
}

/// The parser's stack (D-031): enough for [`MAX_NESTING`] levels in debug builds.
const PARSER_STACK: usize = 8 * 1024 * 1024;

fn unparsable(reason: impl Into<String>) -> Error {
    Error::Unparsable(reason.into())
}

/// Most nested `sh -c` levels followed.
const MAX_DEPTH: usize = 4;
/// Stands for a loop, group or condition that has redirects of its own.
pub(crate) const COMPOUND: &str = "(compound)";

/// Longest command line parsed; longer ones are unparsable (ask).
pub const MAX_LEN: usize = 64 * 1024;

/// Most nested openings (`(`, `{`, `$(`, backquote) allowed. brush-parser recurses on
/// the native stack and a deeply nested line overflows it, which aborts the process
/// (spike S4): the guard keeps a hostile line from crashing the daemon.
pub const MAX_NESTING: usize = 64;

/// Conservative nesting estimate: the running count of openings minus closings,
/// ignoring quotes (over-counting only makes the guard stricter).
fn too_nested(command: &str) -> bool {
    let mut depth: usize = 0;
    let mut deepest: usize = 0;
    let mut backquotes = 0_usize;
    for c in command.chars() {
        match c {
            '(' | '{' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            ')' | '}' => depth = depth.saturating_sub(1),
            '`' => backquotes += 1,
            _ => {}
        }
    }
    deepest > MAX_NESTING || backquotes > MAX_NESTING
}

fn is_opaque(name: &str) -> bool {
    matches!(
        name,
        "eval"
            | "source"
            | "."
            | "xargs"
            | "sudo"
            | "doas"
            | "su"
            | "exec"
            | "trap"
            | "parallel"
            | "watch"
            | "ssh"
    )
}
/// Variables that cannot choose which program runs or what code it loads (D-075), so
/// setting one before a command keeps it static: `PYTHONDONTWRITEBYTECODE=1 python3 …`.
/// Every other name (`PATH`, `LD_PRELOAD`, `PYTHONPATH`, `NODE_OPTIONS`, `GIT_*` …)
/// makes the command known only at run time.
const HARMLESS_VARIABLES: &[&str] = &[
    "PYTHONDONTWRITEBYTECODE",
    "PYTHONUNBUFFERED",
    "NO_COLOR",
    "FORCE_COLOR",
    "CI",
    "TERM",
    "LANG",
    "LC_ALL",
    "TZ",
];

fn is_harmless(a: &Assignment) -> bool {
    matches!(&a.name, AssignmentName::VariableName(n) if HARMLESS_VARIABLES.contains(&n.as_str()))
}

/// Whether arithmetic text assigns (`x = 1`, `x += 1`, `x++`), not only compares.
fn sets_a_variable(text: &str) -> bool {
    let rest = ["==", "!=", "<=", ">="]
        .iter()
        .fold(text.replace("<<=", "=").replace(">>=", "="), |t, op| {
            t.replace(op, " ")
        });
    rest.contains('=') || rest.contains("++") || rest.contains("--")
}

/// Whether `program` is a name looked up in the PATH or a file in a folder of installed
/// programs, not a file of the project (`./env`, `tools/bash`).
fn is_installed(program: &str) -> bool {
    !program.contains('/')
        || [
            "/bin/",
            "/usr/bin/",
            "/usr/local/bin/",
            "/opt/homebrew/bin/",
            "/run/current-system/sw/bin/",
            "/nix/store/",
        ]
        .iter()
        .any(|dir| program.starts_with(dir) && !program.contains("/../"))
}

fn is_wrapper(name: &str) -> bool {
    matches!(
        name,
        "env" | "nohup" | "time" | "nice" | "timeout" | "command" | "builtin" | "stdbuf" | "ionice"
    )
}
fn is_shell(name: &str) -> bool {
    matches!(name, "sh" | "bash" | "zsh" | "dash" | "ksh")
}
/// The commands of `powershell -Command '<script>'` when the script is plain commands
/// known before run time (D-072).
fn powershell_commands(s: &Simple) -> Option<Vec<Simple>> {
    let shell = powershell::windows_shell(s.args.first()?)?;
    if shell != WinShell::PowerShell {
        return None;
    }
    powershell::command_script(&s.args[1..]).and_then(|t| powershell::split(&t))
}
/// Builtins that mvdan/sh parses as declaration clauses; Go reports them as one
/// dynamic `declare` command.
fn is_declaration(name: &str) -> bool {
    matches!(
        name,
        "declare" | "local" | "export" | "readonly" | "typeset" | "nameref"
    )
}

/// Splits a command line into its simple commands. The parser runs on its own thread
/// with a large stack, and a panic in it is an unparsable line, so hostile input can
/// neither crash the daemon nor slip through (D-031).
///
/// # Errors
///
/// [`Error::Unparsable`] when the line cannot be analysed safely.
pub fn split(command: &str) -> Result<Vec<Simple>, Error> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("openchef-shell-parser".to_owned())
            .stack_size(PARSER_STACK)
            .spawn_scoped(scope, || split_depth(command, 0))
            .map_err(|e| unparsable(format!("cannot start the parser: {e}")))?;
        worker
            .join()
            .unwrap_or_else(|_| Err(unparsable("the parser failed on this line")))
    })
}

fn split_depth(command: &str, depth: usize) -> Result<Vec<Simple>, Error> {
    if depth > MAX_DEPTH {
        return Err(unparsable("shells nested too deeply".to_owned()));
    }
    if command.contains('\0') {
        return Err(unparsable("NUL byte".to_owned()));
    }
    if command.len() > MAX_LEN {
        return Err(unparsable(format!("longer than {MAX_LEN} bytes")));
    }
    if too_nested(command) {
        return Err(unparsable(format!("nested deeper than {MAX_NESTING}")));
    }
    let options = ParserOptions::default();
    let mut parser = Parser::new(BufReader::new(command.as_bytes()), &options);
    let program = parser
        .parse_program()
        .map_err(|e| unparsable(e.to_string()))?;
    let mut w = Walker {
        out: Vec::new(),
        depth,
        options,
    };
    for list in &program.complete_commands {
        w.list(list)?;
    }
    Ok(w.out)
}

struct Walker {
    out: Vec<Simple>,
    depth: usize,
    options: ParserOptions,
}

type R = Result<(), Error>;

impl Walker {
    fn list(&mut self, list: &CompoundList) -> R {
        for item in &list.0 {
            self.pipeline(&item.0.first)?;
            for next in &item.0.additional {
                match next {
                    AndOr::And(p) | AndOr::Or(p) => self.pipeline(p)?,
                }
            }
        }
        Ok(())
    }

    fn pipeline(&mut self, p: &Pipeline) -> R {
        for cmd in &p.seq {
            self.command(cmd)?;
        }
        Ok(())
    }

    fn command(&mut self, cmd: &Command) -> R {
        match cmd {
            Command::Simple(s) => self.simple(s),
            Command::Compound(c, redirects) => {
                if let Some(list) = redirects
                    && !list.0.is_empty()
                {
                    let mut s = Simple {
                        args: vec![COMPOUND.to_owned()],
                        ..Simple::default()
                    };
                    for r in &list.0 {
                        self.redirect_into(&mut s, r);
                    }
                    // `2>&1` names no file: the commands inside say it all.
                    if s.dynamic || !s.writes.is_empty() || !s.reads.is_empty() {
                        self.out.push(s);
                    }
                }
                self.compound(c)?;
                if let Some(list) = redirects {
                    for r in &list.0 {
                        self.redirect_substitutions(r)?;
                    }
                }
                Ok(())
            }
            Command::Function(f) => {
                // A function can shadow any command name, which defeats name-based rules.
                self.out.push(Simple {
                    args: vec![format!("function {}", f.fname.value)],
                    dynamic: true,
                    ..Simple::default()
                });
                self.compound(&f.body.0)?;
                if let Some(list) = &f.body.1 {
                    for r in &list.0 {
                        self.redirect_substitutions(r)?;
                    }
                }
                Ok(())
            }
        }
    }

    fn compound(&mut self, c: &CompoundCommand) -> R {
        match c {
            CompoundCommand::Arithmetic(a) => self.substitutions_in_text(&a.expr.value),
            CompoundCommand::ArithmeticForClause(f) => {
                for e in [&f.initializer, &f.condition, &f.updater]
                    .into_iter()
                    .flatten()
                {
                    self.substitutions_in_text(&e.value)?;
                }
                self.list(&f.body.list)
            }
            CompoundCommand::BraceGroup(b) => self.list(&b.list),
            CompoundCommand::Subshell(s) => self.list(&s.list),
            CompoundCommand::ForClause(f) => {
                // `for PATH in .` sets the variable for the commands of its body.
                if !HARMLESS_VARIABLES.contains(&f.variable_name.as_str()) {
                    self.known_at_run_time(format!("for {}", f.variable_name));
                }
                for w in f.values.iter().flatten() {
                    self.word_substitutions(&w.value)?;
                }
                self.list(&f.body.list)
            }
            CompoundCommand::CaseClause(c) => {
                self.word_substitutions(&c.value.value)?;
                for item in &c.cases {
                    for p in &item.patterns {
                        self.word_substitutions(&p.value)?;
                    }
                    if let Some(cmd) = &item.cmd {
                        self.list(cmd)?;
                    }
                }
                Ok(())
            }
            CompoundCommand::IfClause(i) => {
                self.list(&i.condition)?;
                self.list(&i.then)?;
                for e in i.elses.iter().flatten() {
                    if let Some(c) = &e.condition {
                        self.list(c)?;
                    }
                    self.list(&e.body)?;
                }
                Ok(())
            }
            CompoundCommand::WhileClause(w) | CompoundCommand::UntilClause(w) => {
                self.list(&w.0)?;
                self.list(&w.1.list)
            }
            CompoundCommand::Coprocess(c) => self.command(&c.body),
            CompoundCommand::ExtendedTest(t) => self.test_expr(&t.expr),
        }
    }

    fn test_expr(&mut self, e: &ExtendedTestExpr) -> R {
        match e {
            ExtendedTestExpr::And(a, b) | ExtendedTestExpr::Or(a, b) => {
                self.test_expr(a)?;
                self.test_expr(b)
            }
            ExtendedTestExpr::Not(a) | ExtendedTestExpr::Parenthesized(a) => self.test_expr(a),
            ExtendedTestExpr::UnaryTest(p, w) => {
                let names_a_variable = matches!(
                    p,
                    UnaryPredicate::ShellVariableIsSetAndAssigned
                        | UnaryPredicate::ShellVariableIsSetAndNameRef
                );
                self.test_operand(&w.value, names_a_variable)
            }
            ExtendedTestExpr::BinaryTest(p, a, b) => {
                let arithmetic = matches!(
                    p,
                    BinaryPredicate::ArithmeticEqualTo
                        | BinaryPredicate::ArithmeticNotEqualTo
                        | BinaryPredicate::ArithmeticLessThan
                        | BinaryPredicate::ArithmeticLessThanOrEqualTo
                        | BinaryPredicate::ArithmeticGreaterThan
                        | BinaryPredicate::ArithmeticGreaterThanOrEqualTo
                );
                self.test_operand(&a.value, arithmetic)?;
                self.test_operand(&b.value, arithmetic)
            }
        }
    }

    /// A word tested by `[[`: where a variable or a number is `evaluated` (`-v`, `-eq`),
    /// a quoted `a[$(cmd)]` is an array element and runs `cmd`.
    fn test_operand(&mut self, word: &str, evaluated: bool) -> R {
        if evaluated && hides_a_subscript(word) {
            self.known_at_run_time("[[".to_owned());
        }
        self.word_substitutions(word)
    }

    fn simple(&mut self, cmd: &SimpleCommand) -> R {
        let prefix = cmd.prefix.as_ref().map_or(&[][..], |p| &p.0[..]);
        let suffix = cmd.suffix.as_ref().map_or(&[][..], |s| &s.0[..]);
        let mut s = Simple::default();
        for item in prefix.iter().chain(suffix) {
            if let CommandPrefixOrSuffixItem::IoRedirect(r) = item {
                self.redirect_into(&mut s, r);
            }
        }
        // Only assignments before the command name change its environment; brush also
        // parses `NAME=value` arguments (env FOO=1 …, export X=…) as assignments.
        let assigns = prefix.iter().any(
            |i| matches!(i, CommandPrefixOrSuffixItem::AssignmentWord(a, _) if !is_harmless(a)),
        );
        // The words: name, then suffix words and process substitutions in order.
        let mut words: Vec<WordOrProc<'_>> = Vec::new();
        if let Some(name) = &cmd.word_or_name {
            words.push(WordOrProc::Word(&name.value));
        }
        for item in suffix {
            match item {
                CommandPrefixOrSuffixItem::Word(w) => words.push(WordOrProc::Word(&w.value)),
                CommandPrefixOrSuffixItem::ProcessSubstitution(_, sub) => {
                    words.push(WordOrProc::Proc(&sub.list));
                }
                CommandPrefixOrSuffixItem::AssignmentWord(_, w) => {
                    words.push(WordOrProc::Word(&w.value));
                }
                CommandPrefixOrSuffixItem::IoRedirect(_) => {}
            }
        }

        if words.is_empty() {
            // `HOME=x; git status`: the commands after it run with the new value.
            s.dynamic |= assigns;
            if !s.writes.is_empty() || !s.reads.is_empty() || s.dynamic {
                s.args = vec!["(assignment)".to_owned()];
                self.out.push(s);
            }
        } else {
            if assigns {
                // FOO=x cmd: variables like PATH or LD_PRELOAD change what cmd does.
                s.dynamic = true;
            }
            let known = !s.dynamic;
            let mut readings = Vec::new();
            for w in &words {
                match w {
                    WordOrProc::Word(text) => {
                        let Some(lit) = self.literal(text) else {
                            s.dynamic = true;
                            break;
                        };
                        // On Windows the shell may be cmd or PowerShell, where a
                        // backslash is a path separator: the word read that way is
                        // checked as a file too, so `~\.openchef\token` stays private.
                        // Not the program word: it is run, not read (Codex quotes
                        // `"C:\\Windows\\…\\powershell.exe"` with every `\` doubled).
                        if let Some(raw) = self
                            .reading(text, false)
                            .filter(|r| cfg!(windows) && !s.args.is_empty() && *r != lit)
                        {
                            readings.push(raw);
                        }
                        s.args.push(lit);
                    }
                    WordOrProc::Proc(_) => {
                        s.dynamic = true;
                        break;
                    }
                }
            }
            // A PowerShell script that splits is judged command by command in its own
            // syntax, where `\` is a separator: the script read as one word, with the
            // outer shell's `\"` kept, is no path (#586).
            if powershell_commands(&s).is_none() && cmd::script(&s.args).is_none() {
                s.reads.extend(readings);
            }
            if s.args.first().is_some_and(|n| is_declaration(n)) {
                self.out.push(Simple {
                    args: vec!["declare".to_owned()],
                    dynamic: true,
                    ..Simple::default()
                });
            } else if s.args.is_empty() {
                self.out.push(s);
            } else {
                // Not behind a wrapper (`timeout 5 cat *.rs`): its words are not these.
                let patterns = (known && s.dynamic)
                    .then(|| (s.args.clone(), self.globbed(&words).unwrap_or_default()));
                let mut cmds = self.unwrap(s)?;
                if let (Some((args, globbed)), [only]) = (patterns, &mut cmds[..])
                    && only.args == args
                {
                    only.globbed = globbed;
                }
                self.out.extend(cmds);
            }
        }

        // Then what Go's walk finds inside: assignment values, words, redirect targets.
        for item in prefix {
            if let CommandPrefixOrSuffixItem::AssignmentWord(_, w) = item {
                self.word_substitutions(&w.value)?;
            }
        }
        for w in &words {
            match w {
                WordOrProc::Word(text) => self.word_substitutions(text)?,
                WordOrProc::Proc(list) => self.list(list)?,
            }
        }
        for item in prefix.iter().chain(suffix) {
            if let CommandPrefixOrSuffixItem::IoRedirect(r) = item {
                self.redirect_substitutions(r)?;
            }
        }
        Ok(())
    }

    fn unwrap(&self, mut s: Simple) -> Result<Vec<Simple>, Error> {
        let program = s.args[0].clone();
        if powershell::windows_shell(&s.args[0]).is_some() {
            return self.windows_shell(s);
        }
        let name = program.rsplit('/').next().unwrap_or("").to_owned();
        if (is_shell(&name) || is_wrapper(&name)) && !is_installed(&program) {
            // `./env ls` runs the project's own file, not env: the command it seems to
            // wrap still meets the rules, and the line asks.
            s.args[0] = name;
            let mut cmds = self.unwrap(s)?;
            for c in &mut cmds {
                c.known_later(true);
            }
            return Ok(cmds);
        }
        if is_opaque(&name) {
            s.dynamic = true;
            return Ok(vec![s]);
        }
        if is_shell(&name) {
            let (scripts, sure) = shell_scripts(&s.args[1..]);
            if s.args.len() > 1 && (scripts.is_empty() || !sure) {
                s.dynamic = true; // a script file, a startup file or stdin: contents unknown
            }
            if scripts.is_empty() {
                return Ok(vec![s]);
            }
            let mut out = Vec::new();
            for script in scripts {
                // An empty script (Codex starts its shell with one) does what `true` does.
                let script = if script.trim().is_empty() {
                    "true"
                } else {
                    &script
                };
                out.extend(self.nested(script, s.clone())?);
            }
            return Ok(out);
        }
        if matches!(name.as_str(), "test" | "[") && s.args.iter().any(|a| hides_a_subscript(a)) {
            s.dynamic = true; // `test -v 'a[$(cmd)]'` runs cmd
        }
        if name == "command" && is_lookup(&s.args[1..]) {
            // `command -v x` prints how x resolves and runs nothing (#343, D-073).
            return Ok(vec![s]);
        }
        if is_wrapper(&name) {
            let (rest, after) = skip_wrapper_options(&name, &s.args[1..]);
            let dynamic = s.dynamic
                || matches!(
                    after,
                    After::Unknown | After::Environment | After::Folder(_)
                );
            if let After::Folder(dir) = &after {
                s.reads.push(dir.clone());
            }
            if let After::Split(script) = after {
                // `env -S 'rm -rf x' y` splits its string into the command's words.
                let mut line = script;
                for a in &rest {
                    line.push(' ');
                    line.push_str(&quote(a));
                }
                return self.nested(&line, s);
            }
            if rest.is_empty() {
                return Ok(vec![Simple { dynamic, ..s }]);
            }
            let mut out = Vec::new();
            if after == After::Unknown && rest.len() > 1 {
                // The unknown option may have taken the next word as its value: judge
                // the command both ways, so a deny rule matches either reading.
                out = self.unwrap(Simple {
                    args: rest[1..].to_vec(),
                    dynamic,
                    writes: s.writes.clone(),
                    reads: s.reads.clone(),
                    ..Simple::default()
                })?;
            }
            out.extend(self.unwrap(Simple {
                args: rest,
                dynamic,
                writes: s.writes,
                reads: s.reads,
                here: s.here,
                ..Simple::default()
            })?);
            return Ok(out);
        }
        if name == "printf" && s.args.get(1).is_some_and(|a| a.starts_with("-v")) {
            s.dynamic = true; // `printf -v PATH .` sets a variable
        }
        if name == "find"
            && s.args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete"
                )
            })
        {
            s.dynamic = true;
        }
        Ok(vec![s])
    }

    /// The commands of a script that `s` runs (`sh -c`, `env -S`), carrying `s`'s
    /// redirections. What a run-time `s` runs is only known at run time as well, but its
    /// words still meet the refusing rules.
    fn nested(&self, script: &str, s: Simple) -> Result<Vec<Simple>, Error> {
        let mut inner = match split_depth(script, self.depth + 1) {
            Ok(inner) if !s.dynamic || !inner.is_empty() => inner,
            Err(e) if !s.dynamic => return Err(e),
            Ok(_) | Err(_) => return Ok(vec![s]),
        };
        for c in &mut inner {
            c.known_later(s.dynamic);
            c.writes.extend(s.writes.iter().cloned());
            c.reads.extend(s.reads.iter().cloned());
        }
        Ok(inner)
    }

    /// `powershell -Command '<script>'` is split like `sh -c` when the script is plain
    /// commands (D-072); any other use of a Windows shell is only known at run time, so
    /// no "don't ask again" rule names the interpreter.
    fn windows_shell(&self, mut s: Simple) -> Result<Vec<Simple>, Error> {
        if let Some(found) = self.read_by_cmd(&s).or_else(|| self.read_by_any(&s)) {
            return Ok(found);
        }
        let Some(inner) = powershell_commands(&s) else {
            s.dynamic = true;
            return Ok(vec![s]);
        };
        let mut out = Vec::new();
        for mut c in inner {
            c.known_later(s.dynamic);
            c.writes.extend(s.writes.iter().cloned());
            c.reads.extend(s.reads.iter().cloned());
            if powershell::windows_shell(&c.args[0]).is_some() {
                // A shell inside a shell: not followed, so the nesting stays bounded.
                c.known_later(true);
                out.push(c);
            } else {
                out.extend(self.unwrap(c)?);
            }
        }
        Ok(out)
    }

    /// The commands of `cmd.exe /d /s /c '<script>'` (D-147). The script is read as bash
    /// with every `\` kept, as cmd keeps it. Where cmd would still read it another way,
    /// its commands are known only at run time; refusing rules meet them all the same.
    fn read_by_cmd(&self, s: &Simple) -> Option<Vec<Simple>> {
        let script = cmd::script(&s.args)?;
        let mut found = self.script(&script.replace('\\', r"\\"), s)?;
        for c in &mut found {
            c.known_later(!cmd::reads_as_bash(script));
        }
        Some(found)
    }

    /// The commands of `unknown-shell -c '<script>'` (D-147): known before run time only
    /// when bash, cmd and PowerShell read the script alike.
    fn read_by_any(&self, s: &Simple) -> Option<Vec<Simple>> {
        let [shell, option, script] = s.args.as_slice() else {
            return None;
        };
        if shell != "unknown-shell" || option != "-c" {
            return None;
        }
        let mut found = self.script(script, s)?;
        let by_powershell = powershell::split(script).and_then(|cmds| {
            let mut out = Vec::new();
            for mut c in cmds {
                if c.args[0] == "Set-Location" {
                    "cd".clone_into(&mut c.args[0]);
                }
                out.extend(self.unwrap(c).ok()?);
            }
            Some(out)
        });
        let alike = !script.contains('\\')
            && cmd::reads_as_bash(script)
            && by_powershell.is_some_and(|p| p == found);
        for c in &mut found {
            c.known_later(!alike);
        }
        Some(found)
    }

    /// The commands bash sees in `script`, which the shell `s` runs, with `s`'s
    /// redirections. `None` when there are none or it cannot be parsed: `s` then asks.
    fn script(&self, script: &str, s: &Simple) -> Option<Vec<Simple>> {
        let mut found = split_depth(script, self.depth + 1).ok()?;
        for c in &mut found {
            c.known_later(s.dynamic);
            c.writes.extend(s.writes.iter().cloned());
            c.reads.extend(s.reads.iter().cloned());
        }
        (!found.is_empty()).then_some(found)
    }

    /// Records a redirection target as a write or read (Go `redirects`).
    fn redirect_into(&self, s: &mut Simple, r: &IoRedirect) {
        match r {
            IoRedirect::File(_, kind, target) => {
                // The last redirection of standard input holds.
                s.here &= !matches!(
                    kind,
                    IoFileRedirectKind::Read
                        | IoFileRedirectKind::ReadAndWrite
                        | IoFileRedirectKind::DuplicateInput
                );
                let word = match target {
                    IoFileRedirectTarget::Filename(w) | IoFileRedirectTarget::Duplicate(w) => {
                        Some(&w.value)
                    }
                    IoFileRedirectTarget::Fd(_) => None,
                    IoFileRedirectTarget::ProcessSubstitution(..) => {
                        s.dynamic = true;
                        return;
                    }
                };
                let Some(word) = word else { return };
                let lit = self.literal(word);
                match kind {
                    IoFileRedirectKind::Write
                    | IoFileRedirectKind::Append
                    | IoFileRedirectKind::Clobber
                    | IoFileRedirectKind::ReadAndWrite => match lit {
                        None => s.dynamic = true,
                        Some(t) if is_no_file(&t) => {}
                        Some(t) => s.writes.push(t),
                    },
                    IoFileRedirectKind::Read => match lit {
                        None => s.dynamic = true,
                        Some(t) => s.reads.push(t),
                    },
                    // `>&word` writes to the file `word` when it is no descriptor.
                    IoFileRedirectKind::DuplicateInput | IoFileRedirectKind::DuplicateOutput => {
                        match lit {
                            None => s.dynamic = true,
                            Some(t) if is_fd(&t) || is_no_file(&t) => {}
                            Some(t) => s.writes.push(t),
                        }
                    }
                }
            }
            IoRedirect::OutputAndError(w, _) => match self.literal(&w.value) {
                None => s.dynamic = true,
                Some(t) if is_no_file(&t) => {}
                Some(t) => s.writes.push(t),
            },
            // Here-documents and here-strings feed stdin; no file is touched.
            IoRedirect::HereDocument(fd, doc) => {
                if fd.is_none_or(|fd| fd == 0) {
                    s.here = !doc.requires_expansion || !doc.doc.value.contains(['$', '`']);
                }
            }
            IoRedirect::HereString(..) => s.here = false,
        }
    }

    fn redirect_substitutions(&mut self, r: &IoRedirect) -> R {
        match r {
            IoRedirect::File(
                _,
                _,
                IoFileRedirectTarget::Filename(w) | IoFileRedirectTarget::Duplicate(w),
            )
            | IoRedirect::HereString(_, w)
            | IoRedirect::OutputAndError(w, _) => self.word_substitutions(&w.value),
            IoRedirect::File(_, _, IoFileRedirectTarget::ProcessSubstitution(_, sub)) => {
                self.list(&sub.list)
            }
            IoRedirect::File(_, _, IoFileRedirectTarget::Fd(_)) => Ok(()),
            IoRedirect::HereDocument(_, doc) => {
                if doc.requires_expansion {
                    let pieces = brush_parser::word::parse_heredoc(&doc.doc.value, &self.options)
                        .map_err(|e| unparsable(e.to_string()))?;
                    self.pieces_substitutions(&pieces)?;
                }
                Ok(())
            }
        }
    }

    /// The value of a word that needs no expansion at run time (Go `literal`).
    fn literal(&self, word: &str) -> Option<String> {
        self.reading(word, true)
    }

    /// The value of a word without expansion; `posix` drops each escape's backslash as
    /// a POSIX shell does, otherwise the backslash stays, as cmd and PowerShell keep it.
    #[allow(
        clippy::wildcard_enum_match_arm,
        reason = "brush-parser's enum: any piece not listed, today or in a later version, needs expansion and fails closed"
    )]
    fn reading(&self, word: &str, posix: bool) -> Option<String> {
        // A lone bracket opens no pattern: it is the `[` command.
        if word == "[" {
            return Some(word.to_owned());
        }
        let pieces = brush_parser::word::parse(word, &self.options).ok()?;
        let mut out = String::new();
        // The word as the shell looks for expansions in it: quoted parts blanked.
        let mut bare = String::new();
        for (i, p) in pieces.iter().enumerate() {
            match &p.piece {
                WordPiece::Text(t) => {
                    if t.contains(['*', '?', '[']) {
                        return None; // a glob expands at run time
                    }
                    out.push_str(t);
                    bare.push_str(t);
                    continue;
                }
                WordPiece::EscapeSequence(e) => {
                    if e.contains(['*', '?', '[']) {
                        return None;
                    }
                    // The shell drops the backslash: `\rm` runs `rm`.
                    out.push_str(if posix { unescape(e) } else { e });
                }
                WordPiece::TildeExpansion(brush_parser::word::TildeExpr::Home) if i == 0 => {
                    out.push('~');
                }
                WordPiece::SingleQuotedText(t) => out.push_str(t),
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    for q in inner {
                        match &q.piece {
                            WordPiece::Text(t) => out.push_str(t),
                            WordPiece::EscapeSequence(e) => {
                                out.push_str(if posix { unescape(e) } else { e });
                            }
                            _ => return None,
                        }
                    }
                }
                _ => return None,
            }
            bare.push(' ');
        }
        (!is_expanded(&bare)).then_some(out)
    }

    /// The words when each is known or a file pattern; `None` with any other expansion.
    fn globbed(&self, words: &[WordOrProc<'_>]) -> Option<Vec<Word>> {
        let word = |w: &WordOrProc<'_>| match w {
            // On Windows a backslash can separate folders.
            WordOrProc::Word(text) if cfg!(windows) && text.contains('\\') => None,
            WordOrProc::Word(text) => self
                .literal(text)
                .map(Word::Plain)
                .or_else(|| self.pattern(text).map(Word::Pattern)),
            WordOrProc::Proc(_) => None,
        };
        words.iter().map(word).collect()
    }

    /// A word with an unquoted `*` or `?` and otherwise only characters that every shell
    /// takes as they are; a quoted wildcard is not one, and neither is supported.
    fn pattern(&self, word: &str) -> Option<String> {
        let plain = |c: char| c.is_alphanumeric() || "_./-+=,:@%*?".contains(c);
        let mut out = String::new();
        for p in &brush_parser::word::parse(word, &self.options).ok()? {
            if let WordPiece::Text(t) = &p.piece {
                if !t.chars().all(plain) || (out.is_empty() && t.starts_with('=')) {
                    return None;
                }
                out.push_str(t);
            } else {
                let quoted = self.literal(word.get(p.start_index..p.end_index)?)?;
                if quoted.contains(['*', '?', '[', '\\']) {
                    return None;
                }
                out.push_str(&quoted);
            }
        }
        Some(out)
    }

    /// Splits the command substitutions found in a word (Go's walk into words).
    fn word_substitutions(&mut self, word: &str) -> R {
        let pieces = brush_parser::word::parse(word, &self.options)
            .map_err(|e| unparsable(e.to_string()))?;
        self.pieces_substitutions(&pieces)
    }

    fn pieces_substitutions(&mut self, pieces: &[WordPieceWithSource]) -> R {
        for p in pieces {
            match &p.piece {
                WordPiece::CommandSubstitution(text)
                | WordPiece::BackquotedCommandSubstitution(text) => {
                    let inner = split_depth(text, self.depth)?;
                    self.out.extend(inner);
                }
                WordPiece::DoubleQuotedSequence(inner)
                | WordPiece::GettextDoubleQuotedSequence(inner) => {
                    self.pieces_substitutions(inner)?;
                }
                WordPiece::ArithmeticExpression(e) => self.substitutions_in_text(&e.value)?,
                WordPiece::ParameterExpansion(_) => {
                    // ${x:-$(cmd)} hides commands inside the expansion; this port does not
                    // model parameter expansions, so it fails closed.
                    let raw = format!("{:?}", p.piece);
                    if raw.contains("$(") || raw.contains('`') {
                        return Err(unparsable(
                            "command substitution inside a parameter expansion".to_owned(),
                        ));
                    }
                }
                WordPiece::Text(_)
                | WordPiece::SingleQuotedText(_)
                | WordPiece::AnsiCQuotedText(_)
                | WordPiece::TildeExpansion(_)
                | WordPiece::EscapeSequence(_) => {}
            }
        }
        Ok(())
    }

    /// Records something that changes what the commands after it do.
    fn known_at_run_time(&mut self, what: String) {
        self.out.push(Simple {
            args: vec![what],
            dynamic: true,
            ..Simple::default()
        });
    }

    /// Arithmetic text can hold `$(…)`; parse it as a word to find them. It can also set
    /// a variable: `((HOME = 1))`.
    fn substitutions_in_text(&mut self, text: &str) -> R {
        if sets_a_variable(text) {
            self.known_at_run_time("(arithmetic)".to_owned());
        }
        if text.contains("$(") || text.contains('`') {
            self.word_substitutions(text)?;
        }
        Ok(())
    }
}

enum WordOrProc<'a> {
    Word(&'a str),
    Proc(&'a CompoundList),
}

/// The script of a shell invocation with `-c` (alone or in a cluster such as `-lc`):
/// the first word after the options, as the shell reads it. Empty when there is no `-c`
/// or no script after it. `false` when more runs than the script says (a startup file),
/// or when the shells disagree which word it is: then every word that may be it.
fn shell_scripts(args: &[String]) -> (Vec<String>, bool) {
    let mut command = false;
    let mut sure = true;
    let mut words = args.iter();
    while let Some(a) = words.next() {
        let a = a.as_str();
        if a == "--" || a == "-" {
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            if matches!(long, "rcfile" | "init-file") {
                let _file = words.next(); // the option's value, not the script
                sure = false;
            }
            continue;
        }
        let Some(cluster) = a.strip_prefix(['-', '+']) else {
            return (command.then(|| a.to_owned()).into_iter().collect(), sure);
        };
        command |= a.starts_with('-') && cluster.contains('c');
        match cluster.find(['o', 'O']) {
            None => {}
            Some(at) if at + 1 == cluster.len() => {
                let _name = words.next(); // `-o pipefail`, `-O extglob`
            }
            // `-coo a b`: bash takes two names; `-coerrexit`: zsh takes none.
            Some(_) if command => return (words.cloned().collect(), false),
            Some(_) => sure = false,
        }
    }
    let script = words.next().filter(|_| command).cloned();
    (script.into_iter().collect(), sure)
}

/// What follows a wrapper's own options.
#[derive(Debug, PartialEq, Eq)]
enum After {
    /// The wrapped command's words.
    Command,
    /// `env -S`: a string the wrapper splits into the command's first words.
    Split(String),
    /// An option the wrapper may or may not take a value for: where the command starts
    /// is a guess.
    Unknown,
    /// `env` sets a variable that can change what the command runs: the words are
    /// known, the program is not.
    Environment,
    /// `env -C dir`: the command runs in another folder, so its relative paths are not
    /// the ones the words seem to name.
    Folder(String),
}

/// The options a wrapper takes, and whether each takes a value.
fn wrapper_option(name: &str, option: &str) -> Option<bool> {
    let (flags, valued): (&[&str], &[&str]) = match name {
        "env" => (
            &[
                "-i",
                "-0",
                "-v",
                "--ignore-environment",
                "--null",
                "--debug",
            ],
            &["-u", "-C", "-S", "--unset", "--chdir", "--split-string"],
        ),
        "nice" => (&[], &["-n", "--adjustment"]),
        "timeout" => (
            &["-v", "--verbose", "--preserve-status", "--foreground"],
            &["-s", "-k", "--signal", "--kill-after"],
        ),
        "stdbuf" => (&[], &["-i", "-o", "-e", "--input", "--output", "--error"]),
        "ionice" => (&["-t", "--ignore"], &["-c", "-n", "--class", "--classdata"]),
        "time" => (
            &["-p", "-v", "--portability", "--verbose"],
            &["-f", "--format"],
        ),
        "command" => (&["-p", "-v", "-V"], &[]),
        _ => (&[], &[]),
    };
    if flags.contains(&option) {
        Some(false)
    } else if valued.contains(&option) {
        Some(true)
    } else {
        None
    }
}

/// `command [-p] -v|-V name…`: only looks the names up. Any other option, or none of
/// `-v`/`-V`, leaves `command` a wrapper.
fn is_lookup(args: &[String]) -> bool {
    let mut lookup = false;
    for a in args {
        let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty() && *f != "-") else {
            break;
        };
        if !flags.chars().all(|c| matches!(c, 'p' | 'v' | 'V')) {
            return false;
        }
        lookup |= flags.contains(['v', 'V']);
    }
    lookup
}

/// Drops a wrapper's own options (Go `skipWrapperOptions`) and returns the wrapped
/// command's words. An option it does not know makes the result a guess.
fn skip_wrapper_options(name: &str, args: &[String]) -> (Vec<String>, After) {
    let mut after = After::Command;
    // `env PATH=… x` changes what x runs, as `PATH=… x` does (D-021, D-075).
    let mut environment = false;
    let mut words = args.iter().peekable();
    while let Some(a) = words.next_if(|a| a.starts_with('-') || (name == "env" && a.contains('=')))
    {
        let a = a.as_str();
        if a == "--" {
            break;
        }
        if !a.starts_with('-') {
            let variable = a.split_once('=').map_or(a, |(n, _)| n);
            environment |= !HARMLESS_VARIABLES.contains(&variable);
            continue; // `env FOO=1`
        }
        if (name == "env" && a == "-") || (name == "nice" && is_niceness(a)) {
            continue; // `env -` (= -i), `nice -10`
        }
        let (option, attached) = split_option(name, a);
        match wrapper_option(name, option) {
            Some(false) => {}
            None => after = After::Unknown,
            Some(true) => {
                let value = attached
                    .or_else(|| words.next().cloned())
                    .unwrap_or_default();
                if name == "env" && matches!(option, "-S" | "--split-string") {
                    if environment || matches!(after, After::Folder(_)) {
                        // Nothing static is left to check: the whole line asks.
                        return (Vec::new(), After::Environment);
                    }
                    return (words.cloned().collect(), After::Split(value));
                }
                if name == "env" && matches!(option, "-C" | "--chdir") {
                    after = After::Folder(value);
                }
            }
        }
    }
    let mut rest: Vec<String> = words.cloned().collect();
    if name == "timeout" && !rest.is_empty() {
        rest.remove(0); // the duration
    }
    if environment && after == After::Command {
        after = After::Environment;
    }
    (rest, after)
}

/// An option and its attached value: `--split-string=x`, `-Sx`.
fn split_option<'a>(name: &str, a: &'a str) -> (&'a str, Option<String>) {
    if a.starts_with("--") {
        return match a.split_once('=') {
            Some((o, v)) => (o, Some(v.to_owned())),
            None => (a, None),
        };
    }
    match (a.get(..2), a.get(2..)) {
        (Some(o), Some(v)) if !v.is_empty() && wrapper_option(name, o) == Some(true) => {
            (o, Some(v.to_owned()))
        }
        _ => (a, None),
    }
}

/// `nice -10`, `nice --5`: an old-style niceness.
fn is_niceness(a: &str) -> bool {
    let digits = a.trim_start_matches('-');
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// A word as written in a shell line, so splitting the line gives the word back.
pub(crate) fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// Whether the shell makes other words of this one, its quoted parts blanked: a brace
/// list (`{a,b}`, `{1..3}`), or in zsh `=rm`, the path of the program `rm`.
fn is_expanded(bare: &str) -> bool {
    let list = |from: usize| {
        let (word, mut depth, mut listed) = (&bare[from..], 0_u32, false);
        for (at, c) in word.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 1 => return listed,
                '}' => depth -= 1,
                ',' => listed |= depth == 1,
                '.' => listed |= depth == 1 && word[at..].starts_with(".."),
                _ => {}
            }
        }
        false
    };
    bare.match_indices('{').any(|(from, _)| list(from))
        || bare
            .strip_prefix('=')
            .is_some_and(|program| !program.is_empty() && !program.starts_with('='))
}

/// An escape's character without its backslash (a line continuation is nothing).
fn unescape(e: &str) -> &str {
    match e.strip_prefix('\\') {
        Some("\n") => "",
        Some(c) => c,
        None => e,
    }
}

/// A device that a redirect may name without touching a file.
fn is_no_file(s: &str) -> bool {
    matches!(s, "/dev/null" | "/dev/stdout" | "/dev/stderr")
}

/// Whether a tested word can be an array element whose subscript the shell evaluates:
/// a `[` beside a quote, an escape or an expansion. A pattern such as `[a-z]*` is not.
fn hides_a_subscript(word: &str) -> bool {
    word.contains('[') && word.contains(['$', '`', '\\', '\'', '"'])
}

fn is_fd(s: &str) -> bool {
    s == "-" || (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::split;

    proptest! {
        /// D-129: quoted as the Claude adapter quotes it, a script is one word of the
        /// command line and holds exactly what the agent wrote.
        #[test]
        fn a_quoted_script_arrives_unchanged(
            script in r#"([a-zA-Z.$(){}|;&'"\\`#@*?<>~%,=\- \t\r\n]|é|\u{a0}|’){0,60}"#
        ) {
            let quoted = script.replace('\'', r"'\''");
            let got = split(&format!("run '{quoted}'")).unwrap_or_default();
            prop_assert_eq!(got.len(), 1);
            prop_assert_eq!(&got[0].args, &["run".to_owned(), script]);
            prop_assert!(!got[0].dynamic);
        }
    }
}
