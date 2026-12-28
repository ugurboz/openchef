//! Scripts an agent runs through `cmd.exe /d /s /c` (Qwen Code on Windows, D-147). The
//! bash parser reads them; this module says when that is not how cmd reads them.

/// The script of `cmd.exe /d /s /c '<script>'`, the only form an adapter writes. Any
/// other use of cmd stays known only at run time.
pub(super) fn script(args: &[String]) -> Option<&str> {
    let [program, options @ .., script] = args else {
        return None;
    };
    (program == "cmd.exe" && options == ["/d", "/s", "/c"]).then_some(script)
}

/// Whether cmd and bash find the same commands and words in `script`, `\` aside:
///
/// - `%NAME%` and `!NAME!` expand in cmd, also inside `"`, and `^` escapes there;
/// - `'`, `#` and `;` quote, comment and separate only in bash;
/// - `\"` is a quote to cmd, so a `&` behind it runs a command;
/// - cmd runs a program for `((` and redirects at a `>` inside `[[`;
/// - `&>` separates two commands, and a `,` or `=` ends the file of a redirection;
/// - white space such as U+00A0 separates only in cmd (U+180E there too);
/// - a line break ends the script in cmd. Other control characters are not modelled.
///
/// With these gone every `"` toggles quoting in both, and an odd one is no bash.
pub(super) fn reads_as_bash(script: &str) -> bool {
    !script.contains(['%', '!', '^', '\'', '#', ';'])
        && !["\\\"", "((", "[[", "&>"]
            .iter()
            .any(|s| script.contains(s))
        && script.split(['<', '>']).skip(1).all(ends_alike)
        && !script.contains(|c: char| {
            (c.is_control() || c.is_whitespace() || c == '\u{180E}') && c != ' ' && c != '\t'
        })
}

/// Whether what follows a `<` or `>` names the same file or handle in both.
fn ends_alike(rest: &str) -> bool {
    let target = rest.split_whitespace().next().unwrap_or_default();
    match target.strip_prefix('&') {
        Some(handle) => {
            handle.starts_with(['1', '2'])
                && matches!(handle.chars().nth(1), None | Some('|' | '&' | ')'))
        }
        None => !target.contains([',', '=']),
    }
}
