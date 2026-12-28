//! Scripts an agent runs through `powershell.exe -Command` (Codex on Windows wraps every
//! command so, D-072). A script of plain commands with literal words, joined by `;`,
//! `|`, `&&`, `||`, new lines and `if (…) {…}` blocks, is split into its simple
//! commands; `$LASTEXITCODE` may stand in what `Write-Output` and `echo` print (D-144).
//! Anything else (other variables, subexpressions, script blocks, redirections, the
//! call operator, provider paths) gives `None`, and the caller marks the whole command
//! as known only at run time, so it asks.

use std::iter::Peekable;
use std::str::Chars;

use super::Simple;

/// A Windows command interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WinShell {
    /// `powershell` or `pwsh`.
    PowerShell,
    /// `cmd`.
    Cmd,
    /// `unknown-shell`: no program, but how an adapter hands on a command when it does
    /// not know the agent's shell (D-147).
    Unknown,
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
        "unknown-shell" => Some(WinShell::Unknown),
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
    Word(Word),
    /// `;`, `|`, `&&`, `||` or a new line: the next word starts a command.
    End,
    Open(char),
    Close(char),
}

/// One word of a command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Word {
    text: String,
    /// Quoted or an element of an array: never a parameter, even when it starts with `-`.
    operand: bool,
}

/// The exit code of the last program: a number, or nothing before the first one.
const EXIT_CODE: &str = "$LASTEXITCODE";

/// The rest of [`EXIT_CODE`] after its `$`, in any case; `None` for any other variable,
/// and for a property of it, which only a word outside quotes can name.
fn exit_code(chars: &mut Peekable<Chars<'_>>, quoted: bool) -> Option<&'static str> {
    for want in EXIT_CODE.chars().skip(1) {
        chars.next_if(|c| c.eq_ignore_ascii_case(&want))?;
    }
    let goes_on =
        |c: &char| c.is_alphanumeric() || matches!(c, '_' | ':') || (*c == '.' && !quoted);
    (!chars.peek().is_some_and(goes_on)).then_some(EXIT_CODE)
}

/// Words with PowerShell's quoting; `None` on any character that expands, redirects
/// or runs something at run time.
fn tokens(script: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut word: Option<Word> = None;
    let mut in_array = false;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // A comma separates array elements: each is an argument of its own.
            ' ' | '\t' => flush(&mut word, &mut out),
            ',' => {
                flush(&mut word, &mut out);
                in_array = true;
            }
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
                let w = begin(&mut word, &mut in_array);
                w.operand = true;
                let w = &mut w.text;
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
                let w = begin(&mut word, &mut in_array);
                w.operand = true;
                let w = &mut w.text;
                loop {
                    match chars.next()? {
                        '"' if chars.next_if_eq(&'"').is_some() => w.push('"'),
                        '"' => break,
                        '$' => w.push_str(exit_code(&mut chars, true)?),
                        '`' => return None,
                        q if smart(q) => return None,
                        q => w.push(q),
                    }
                }
            }
            '$' => {
                let code = exit_code(&mut chars, false)?;
                begin(&mut word, &mut in_array).text.push_str(code);
            }
            '`' | '@' | '<' | '>' | '[' | ']' | '#' | '%' | '(' | '{' => return None,
            // PowerShell also separates words at other white space, such as U+00A0.
            c if smart(c) || c.is_whitespace() || c.is_control() => return None,
            // A parameter ends at an unquoted `.`: `-m1./../x` is `-m1` and `./../x`.
            '.' if word.as_ref().is_some_and(|w| parameter(&w.text)) => return None,
            c => begin(&mut word, &mut in_array).text.push(c),
        }
    }
    flush(&mut word, &mut out);
    Some(out)
}

/// Whether PowerShell reads a word that starts like `w` as a parameter: `--long` is not one.
fn parameter(w: &str) -> bool {
    w.starts_with('-') && !w.starts_with("--")
}

/// PowerShell reads typographic quotes as quotes and dashes as `-`.
fn smart(c: char) -> bool {
    ('\u{2013}'..='\u{201E}').contains(&c)
}

/// The word being read, or a new one, which a comma before it makes an array element.
fn begin<'a>(word: &'a mut Option<Word>, in_array: &mut bool) -> &'a mut Word {
    word.get_or_insert_with(|| Word {
        operand: std::mem::take(in_array),
        ..Word::default()
    })
}

fn flush(word: &mut Option<Word>, out: &mut Vec<Token>) {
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
            Some((Token::Word(w), tail)) if w.text.eq_ignore_ascii_case("if") => {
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
            Some(Token::Word(w)) => w.text.to_ascii_lowercase(),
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

/// The read-only cmdlets (D-072), `Set-Content` (D-144), and `Set-Location`, which is
/// followed as `cd` is (D-084, #438), with the aliases Windows PowerShell and pwsh share
/// for them. `cat`, `ls`, `echo` and `pwd` are left as they are: pwsh on unix runs the
/// programs of those names, and both meanings only read.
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
    ("Format-Table", &["ft"]),
    ("Set-Content", &[]),
];

/// A command's words as the permission rules see them. A cmdlet gets its canonical
/// name and lower-case parameters (PowerShell ignores their case); its words expand
/// wildcards and provider paths (`env:`, `HKLM:`), so those make it dynamic, and so does
/// an operand that the argument tables would take for a parameter (`a,'-encoding',b`
/// names three files).
fn command(words: Vec<Word>) -> Option<Simple> {
    let first = words.first()?.text.to_ascii_lowercase();
    if KEYWORDS.contains(&first.as_str()) {
        return None;
    }
    let canonical = CMDLETS.iter().find(|(name, aliases)| {
        name.eq_ignore_ascii_case(&first) || aliases.contains(&first.as_str())
    });
    let cmdlet = canonical.is_some() || first.contains('-');
    // Left as they are (see CMDLETS), but where they are cmdlets their words expand too.
    let either = matches!(first.as_str(), "cat" | "ls");
    let name = canonical.map_or_else(|| words[0].text.clone(), |(name, _)| (*name).to_owned());
    let prints = matches!(name.as_str(), "Write-Output" | "echo");
    let mut args = vec![name.clone()];
    let mut dynamic = name.contains(EXIT_CODE);
    // The next word is the text `Set-Content` writes: it names and expands nothing.
    let mut content = false;
    for Word { mut text, operand } in words.into_iter().skip(1) {
        // Empty before the first program ran, so it could shape a path (`.$LASTEXITCODE./x`).
        dynamic |= !prints && text.contains(EXIT_CODE);
        if !cmdlet {
            dynamic |= !prints && respelled(&text);
            dynamic |= either
                && (text.contains(['*', '?'])
                    || provider(&text)
                    || (operand && text.starts_with('-')));
        } else if !std::mem::take(&mut content) {
            if text.starts_with('-') {
                dynamic |= operand;
                text = text.to_ascii_lowercase();
                content = name == "Set-Content" && text == "-value";
            }
            if !cfg!(windows) {
                // PowerShell takes `\` as a separator on unix too.
                text = text.replace('\\', "/");
            }
            dynamic |= text.contains(['*', '?']) || provider(&text);
        }
        args.push(text);
    }
    Some(Simple {
        args,
        dynamic,
        ..Simple::default()
    })
}

/// Whether Windows PowerShell 5.1 hands a program another word than `w`: it drops an empty
/// one, and it does not escape a `"` or the `\` before the quote it adds, so
/// `rg 'x" --pre=evil "y'` runs `rg` with the option `--pre=evil` (measured, D-144).
fn respelled(w: &str) -> bool {
    w.is_empty() || w.contains('"') || (w.contains(char::is_whitespace) && w.ends_with('\\'))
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
