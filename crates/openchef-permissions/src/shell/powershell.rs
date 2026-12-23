//! Scripts an agent runs through `powershell.exe -Command` (Codex on Windows wraps every
//! command so, D-072). A script of plain commands with literal words, joined by `;`,
//! `|`, `&&`, `||`, new lines and `if (…) {…}` blocks, is split into its simple
//! commands. Anything else (variables, subexpressions, script blocks, redirections, the
//! call operator, provider paths) gives `None`, and the caller marks the whole command
//! as known only at run time, so it asks.

use super::Simple;

/// A Windows command interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WinShell {
    /// `powershell` or `pwsh`.
    PowerShell,
    /// `cmd`.
    Cmd,
}

/// The Windows interpreter `program` names, with or without a folder (`\` or `/`) and
/// `.exe`, in any case.
pub(super) fn windows_shell(program: &str) -> Option<WinShell> {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "powershell" | "pwsh" => Some(WinShell::PowerShell),
        "cmd" => Some(WinShell::Cmd),
        _ => None,
    }
}

/// The script `powershell -Command` runs: the arguments after `-Command`, joined by
/// spaces as PowerShell joins them. `None` for a script file, an encoded command,
/// stdin, or an option not listed here.
pub(super) fn command_script(args: &[String]) -> Option<String> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        let option = a.strip_prefix(['-', '/'])?.to_ascii_lowercase();
        match option.as_str() {
            "command" | "c" => {
                let rest = args.get(i + 1..)?;
                return match rest.first() {
                    None => None,
                    Some(first) if first == "-" => None,
                    Some(_) => Some(rest.join(" ")),
                };
            }
            "noprofile" | "nop" | "nologo" | "noninteractive" | "noni" => i += 1,
            "executionpolicy" | "ep" | "ex" => i += 2,
            _ => return None,
        }
    }
    None
}

/// The simple commands of a script, or `None` when it is more than plain commands.
pub(super) fn split(script: &str) -> Option<Vec<Simple>> {
    let tokens = tokens(script)?;
    let mut rest = tokens.as_slice();
    let mut out = Vec::new();
    block(&mut rest, None, &mut out)?;
    Some(out)
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    /// `;`, `|`, `&&`, `||` or a new line: the next word starts a command.
    End,
    Open(char),
    Close(char),
}

/// Words with PowerShell's quoting; `None` on any character that expands, redirects
/// or runs something at run time.
fn tokens(script: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // A comma separates array elements: each is an argument of its own.
            ' ' | '\t' | ',' => flush(&mut word, &mut out),
            '\r' | '\n' | ';' | '|' => {
                if c == '|' {
                    chars.next_if_eq(&'|');
                }
                flush(&mut word, &mut out);
                out.push(Token::End);
            }
            '&' => {
                // `&&` chains; a lone `&` is the call operator or a background job.
                chars.next_if_eq(&'&')?;
                flush(&mut word, &mut out);
                out.push(Token::End);
            }
            '(' | '{' if word.is_none() => out.push(Token::Open(c)),
            ')' | '}' => {
                flush(&mut word, &mut out);
                out.push(Token::Close(c));
            }
            '\'' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' if chars.next_if_eq(&'\'').is_some() => w.push('\''),
                        '\'' => break,
                        q if smart(q) => return None,
                        q => w.push(q),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '"' if chars.next_if_eq(&'"').is_some() => w.push('"'),
                        '"' => break,
                        '$' | '`' => return None,
                        q if smart(q) => return None,
                        q => w.push(q),
                    }
                }
            }
            '$' | '`' | '@' | '<' | '>' | '[' | ']' | '#' | '%' | '(' | '{' => return None,
            // PowerShell also separates words at other white space, such as U+00A0.
            c if smart(c) || c.is_whitespace() || c.is_control() => return None,
            c => word.get_or_insert_with(String::new).push(c),
        }
    }
    flush(&mut word, &mut out);
    Some(out)
}

/// PowerShell reads typographic quotes as quotes and dashes as `-`.
fn smart(c: char) -> bool {
    ('\u{2013}'..='\u{201E}').contains(&c)
}

fn flush(word: &mut Option<String>, out: &mut Vec<Token>) {
    if let Some(w) = word.take() {
        out.push(Token::Word(w));
    }
}

/// Statements until the bracket `close`, or until the end when `close` is `None`.
fn block(rest: &mut &[Token], close: Option<char>, out: &mut Vec<Simple>) -> Option<()> {
    loop {
        match rest.split_first() {
            None => return close.is_none().then_some(()),
            Some((Token::End, tail)) => *rest = tail,
            Some((Token::Close(c), tail)) => {
                *rest = tail;
                return (Some(*c) == close).then_some(());
            }
            Some((Token::Open(_), _)) => return None,
            Some((Token::Word(w), tail)) if w.eq_ignore_ascii_case("if") => {
                *rest = tail;
                if_clause(rest, out)?;
            }
            Some((Token::Word(_), _)) => out.push(statement(rest)?),
        }
    }
}

/// `(…) {…}` after `if`, then any `elseif (…) {…}` and one `else {…}`. Both branches
/// are reported: either may run.
fn if_clause(rest: &mut &[Token], out: &mut Vec<Simple>) -> Option<()> {
    loop {
        bracketed(rest, '(', ')', out)?;
        bracketed(rest, '{', '}', out)?;
        let next = rest.iter().position(|t| *t != Token::End);
        let keyword = match next.and_then(|i| rest.get(i)) {
            Some(Token::Word(w)) => w.to_ascii_lowercase(),
            _ => return Some(()),
        };
        match keyword.as_str() {
            "elseif" => *rest = rest.get(next? + 1..)?,
            "else" => {
                *rest = rest.get(next? + 1..)?;
                return bracketed(rest, '{', '}', out);
            }
            _ => return Some(()),
        }
    }
}

fn bracketed(rest: &mut &[Token], open: char, close: char, out: &mut Vec<Simple>) -> Option<()> {
    match rest.split_first() {
        Some((Token::Open(c), tail)) if *c == open => *rest = tail,
        _ => return None,
    }
    block(rest, Some(close), out)
}

/// One command: its words up to the next `End` or bracket.
fn statement(rest: &mut &[Token]) -> Option<Simple> {
    let mut words = Vec::new();
    while let Some((Token::Word(w), tail)) = rest.split_first() {
        words.push(w.clone());
        *rest = tail;
    }
    if matches!(rest.first(), Some(Token::Open(_))) {
        return None;
    }
    command(words)
}

/// Words that start a language construct rather than a command.
const KEYWORDS: &[&str] = &[
    "begin",
    "break",
    "catch",
    "class",
    "continue",
    "data",
    "do",
    "dynamicparam",
    "else",
    "elseif",
    "end",
    "enum",
    "exit",
    "filter",
    "finally",
    "for",
    "foreach",
    "function",
    "param",
    "process",
    "return",
    "switch",
    "throw",
    "trap",
    "try",
    "until",
    "using",
    "while",
    "workflow",
];

/// The read-only cmdlets (D-072), and `Set-Location`, which is followed as `cd` is
/// (D-084, #438), with the aliases Windows PowerShell and pwsh share for them. `cat`,
/// `ls`, `echo` and `pwd` are left as they are: pwsh on unix runs the programs of those
/// names, and both meanings only read.
const CMDLETS: &[(&str, &[&str])] = &[
    ("Get-Content", &["gc", "type"]),
    ("Get-ChildItem", &["gci", "dir"]),
    ("Select-String", &["sls"]),
    ("Test-Path", &[]),
    ("Resolve-Path", &["rvpa"]),
    ("Get-Location", &["gl"]),
    ("Set-Location", &["sl", "cd", "chdir"]),
    ("Write-Output", &[]),
    ("Select-Object", &["select"]),
    ("Measure-Object", &["measure"]),
    ("Sort-Object", &[]),
];

/// A command's words as the permission rules see them. A cmdlet gets its canonical
/// name and lower-case parameters (PowerShell ignores their case); its words expand
/// wildcards and provider paths (`env:`, `HKLM:`), so those make it dynamic.
fn command(mut words: Vec<String>) -> Option<Simple> {
    let first = words.first()?.to_ascii_lowercase();
    if KEYWORDS.contains(&first.as_str()) {
        return None;
    }
    let canonical = CMDLETS.iter().find(|(name, aliases)| {
        name.eq_ignore_ascii_case(&first) || aliases.contains(&first.as_str())
    });
    let cmdlet = canonical.is_some() || first.contains('-');
    if let (Some((name, _)), Some(w)) = (canonical, words.first_mut()) {
        (*name).clone_into(w);
    }
    let mut dynamic = false;
    if cmdlet {
        for w in words.iter_mut().skip(1) {
            if w.starts_with('-') {
                *w = w.to_ascii_lowercase();
            }
            if !cfg!(windows) {
                // PowerShell takes `\` as a separator on unix too.
                *w = w.replace('\\', "/");
            }
            dynamic |= w.contains(['*', '?']) || provider(w);
        }
    }
    Some(Simple {
        args: words,
        dynamic,
        ..Simple::default()
    })
}

/// A `name:` path other than a drive letter (`C:\x`).
fn provider(w: &str) -> bool {
    let Some(at) = w.find(':') else {
        return false;
    };
    let drive = at == 1
        && w.starts_with(|c: char| c.is_ascii_alphabetic())
        && w[2..].starts_with(['\\', '/']);
    !drive
}
