//! "Yes, and don't ask again" (D-056): the allow rules a person's answer adds to a
//! settings file, in the Claude Code syntax Claude Code itself writes.

use std::path::{Path, PathBuf};

use crate::rule::{git_subcommand, is_edit, is_read, program_name, within};
use crate::shell::{COMPOUND, split};
use crate::{Error, Evaluator, Request, Rule, pathguard};

/// "Never ask again": every tool a person can be asked about. Deny rules, the user's
/// ask rules and OpenChef's invariants still decide first.
pub const EVERYTHING: &[&str] = &["Bash", "Read", "Edit", "WebFetch", "WebSearch", "mcp__*"];

/// Programs whose first word says what they do (`git push`, `npm install`): their
/// rule keeps that word, so allowing `npm test` does not allow `npm publish`.
const SUBCOMMANDS: &[&str] = &[
    "git", "cargo", "npm", "pnpm", "yarn", "bun", "go", "docker", "kubectl", "pip", "pip3", "uv",
    "poetry", "brew", "gh", "dotnet", "swift", "rustup", "deno",
];

/// File changes anywhere in the project a rule belongs to, and nowhere else.
pub const EDITS_HERE: &str = "Edit(./**)";

/// The allow rules that cover `req` and requests like it: `Bash(npm install:*)` for
/// each command of a line that needs one, [`EDITS_HERE`] for file changes in the
/// project, the file itself for one outside it, `Read(//dir/**)` for each folder read,
/// `WebFetch(domain:host)`, or the tool itself. Commands only known at run time get
/// none; an empty list means there is nothing to remember.
#[must_use]
pub fn rules_for(req: &Request, eval: &Evaluator) -> Vec<String> {
    let found = match req.tool.as_str() {
        "Bash" => command_rules(req.command.as_deref().unwrap_or("")),
        t if is_edit(t) => req
            .paths
            .iter()
            .filter_map(|p| edit_rule(p, eval))
            .collect(),
        t if is_read(t) => req
            .paths
            .iter()
            .filter_map(|p| folder_rule(p, &eval.home))
            .collect(),
        "WebFetch" => req
            .url
            .as_deref()
            .and_then(crate::rule::host_of)
            .map(|h| format!("WebFetch(domain:{h})"))
            .into_iter()
            .collect(),
        "" => Vec::new(),
        t => vec![t.to_owned()],
    };
    let mut out: Vec<String> = Vec::new();
    for r in found {
        if Rule::parse(&r).is_ok() && !out.contains(&r) {
            out.push(r);
        }
    }
    out
}

/// One prefix rule per command of the line that does not already run freely. A loop's own
/// redirects have no name a rule could hold.
#[must_use]
pub fn command_rules(command: &str) -> Vec<String> {
    let Ok(cmds) = split(command) else {
        return Vec::new();
    };
    cmds.iter()
        .filter(|s| !s.dynamic && crate::risk::read_only(s).is_none())
        .filter_map(|s| {
            let (program, rest) = s.args.split_first().filter(|(p, _)| *p != COMPOUND)?;
            let name = program_name(program);
            if !SUBCOMMANDS.contains(&name.as_str()) {
                return Some(format!("Bash({program}:*)"));
            }
            // The rule keeps every word up to the subcommand: one for the program
            // alone would allow every subcommand (`git --no-pager fetch` must not
            // allow `git clean`). Options it cannot place get no rule.
            let sub = match name.as_str() {
                "git" => git_subcommand(rest)?,
                _ => rest.iter().take_while(|w| w.starts_with('-')).count(),
            };
            if name != "git" && sub > 0 {
                return None;
            }
            let words = rest.get(..=sub).unwrap_or(rest);
            (!words.is_empty()).then(|| format!("Bash({program} {}:*)", words.join(" ")))
        })
        .collect()
}

/// A yes to one change covers the project's files. Outside the project it covers that
/// file alone: next to it may lie `~/.zshrc` or `~/.ssh`.
fn edit_rule(p: &Path, eval: &Evaluator) -> Option<String> {
    if pathguard::is_within(
        &eval.workspace,
        &pathguard::absolute(&p.to_string_lossy(), &eval.workspace, &eval.home),
    )
    .unwrap_or(false)
    {
        return Some(EDITS_HERE.to_owned());
    }
    absolute_rule("Edit", p, "")
}

/// `Read(//folder/**)` for the folder holding `p`; the file alone when that folder holds
/// the user's home, whose dotfiles hold secrets.
fn folder_rule(p: &Path, home: &Path) -> Option<String> {
    let folder = p.parent()?;
    if within(home, folder) {
        return absolute_rule("Read", p, "");
    }
    absolute_rule("Read", folder, "/**")
}

/// `Tool(//path)`: `//` marks an absolute path, with `/` separators, the form the matcher
/// compares (`//C:/x/**` on Windows).
fn absolute_rule(tool: &str, p: &Path, below: &str) -> Option<String> {
    let path = p.to_str()?.replace('\\', "/");
    let path = path.trim_start_matches('/');
    (!path.is_empty()).then(|| format!("{tool}(//{path}{below})"))
}

fn settings_error(path: &Path, problem: String) -> Error {
    Error::Settings {
        path: path.to_path_buf(),
        problems: vec![problem],
    }
}

/// Adds `rules` to `permissions.allow` of the settings file at `path`, creating the
/// file and its folder when missing. The rest of the file, comments included, stays
/// as it was; rules already there are not repeated. The new file replaces the old one
/// in one step, so a reader never sees half of it.
///
/// # Errors
///
/// [`Error::BadRule`] for a malformed rule; [`Error::Settings`] when the file cannot
/// be read, parsed or written, or its `permissions.allow` is not a list.
pub fn allow(path: &Path, rules: &[String]) -> Result<(), Error> {
    for r in rules {
        Rule::parse(r)?;
    }
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(settings_error(path, format!("read: {e}"))),
    };
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| settings_error(path, e.to_string()))?;
    let permissions = doc
        .entry("permissions")
        .or_insert_with(toml_edit::table)
        .as_table_like_mut()
        .ok_or_else(|| settings_error(path, "permissions is not a table".into()))?;
    let list = permissions
        .entry("allow")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| settings_error(path, "permissions.allow is not a list".into()))?;
    for r in rules {
        if !list.iter().any(|v| v.as_str() == Some(r.as_str())) {
            list.push(r.as_str());
        }
    }
    write_whole(path, &doc.to_string())
}

/// Takes `rules` out of `permissions.allow` of the settings file at `path` again; the
/// rest of the file stays as it was, and a file that has none of them is not written.
///
/// # Errors
///
/// [`Error::Settings`] when the file cannot be read, parsed or written.
pub fn forget(path: &Path, rules: &[String]) -> Result<(), Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(settings_error(path, format!("read: {e}"))),
    };
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .map_err(|e: toml_edit::TomlError| settings_error(path, e.to_string()))?;
    let Some(list) = doc
        .get_mut("permissions")
        .and_then(|p| p.get_mut("allow"))
        .and_then(toml_edit::Item::as_array_mut)
    else {
        return Ok(());
    };
    let before = list.len();
    list.retain(|v| !rules.iter().any(|r| v.as_str() == Some(r.as_str())));
    if list.len() == before {
        return Ok(());
    }
    write_whole(path, &doc.to_string())
}

/// Writes `text` beside `path` and renames it over `path`.
fn write_whole(path: &Path, text: &str) -> Result<(), Error> {
    let io = |what: &str, e: std::io::Error| settings_error(path, format!("{what}: {e}"));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io("create folder", e))?;
    }
    let mut tmp: PathBuf = path.to_path_buf().into_os_string().into();
    tmp.as_mut_os_string().push(".tmp");
    std::fs::write(&tmp, text).map_err(|e| io("write", e))?;
    std::fs::rename(&tmp, path).map_err(|e| io("replace", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(req: &Request) -> Vec<String> {
        let root = if cfg!(windows) { "C:" } else { "" };
        let at = |p: &str| PathBuf::from(format!("{root}{p}"));
        let eval = Evaluator::new(
            crate::Policy::default(),
            &at("/w"),
            &at("/home/u"),
            Vec::new(),
        )
        .unwrap();
        rules_for(req, &eval)
    }

    fn bash(c: &str) -> Request {
        Request {
            tool: "Bash".into(),
            command: Some(c.into()),
            ..Request::default()
        }
    }

    #[test]
    fn rules_name_the_command_and_its_subcommand() {
        assert_eq!(
            rules(&bash("npm install left-pad")),
            ["Bash(npm install:*)"]
        );
        assert_eq!(rules(&bash("make -j4 deploy")), ["Bash(make:*)"]);
        assert_eq!(
            rules(&bash("git --no-pager fetch")),
            ["Bash(git --no-pager fetch:*)"],
            "global options stay in the rule; the subcommand is never dropped"
        );
        assert_eq!(
            rules(&bash("git -C sub fetch origin")),
            ["Bash(git -C sub fetch:*)"]
        );
        assert_eq!(
            rules(&bash("/usr/bin/git fetch origin")),
            ["Bash(/usr/bin/git fetch:*)"]
        );
        assert!(rules(&bash("git -c alias.x=y x")).is_empty(), "an alias");
        assert!(rules(&bash("npm -g install x")).is_empty(), "options first");
        assert_eq!(
            rules(&bash("/bin/zsh -lc \"ls && npm test && curl -s x\"")),
            ["Bash(npm test:*)", "Bash(curl:*)"],
            "read-only commands need no rule; wrappers are unwrapped"
        );
        assert_eq!(rules(&bash("npm test; npm test")), ["Bash(npm test:*)"]);
        assert!(rules(&bash("$CMD --x")).is_empty(), "run-time commands");
        assert!(rules(&bash("echo 'oops")).is_empty(), "unparsable");
    }

    #[test]
    fn rules_never_name_a_windows_shell() {
        // D-072: a plain `powershell -Command` script is split like `sh -c`; any other
        // use of the interpreter is a run-time command, so no rule allows it wholesale.
        let ps = r#""C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe""#;
        assert_eq!(
            rules(&bash(&format!(
                "{ps} -Command 'npm install x; Get-Content a.txt'"
            ))),
            ["Bash(npm install:*)"]
        );
        for c in [
            format!("{ps} -Command '$x = Get-Content a.txt'"),
            format!("{ps} -EncodedCommand ZQBjAGgAbwA="),
            "cmd.exe /c type a.txt".to_owned(),
        ] {
            assert!(rules(&bash(&c)).is_empty(), "{c}");
        }
    }

    #[test]
    fn rules_for_other_tools() {
        let tool = |t: &str, paths: &[&str], url: Option<&str>| Request {
            tool: t.into(),
            paths: paths.iter().map(PathBuf::from).collect(),
            url: url.map(Into::into),
            ..Request::default()
        };
        assert_eq!(
            rules(&tool("Write", &["/w/src/a.rs"], None)),
            [super::EDITS_HERE]
        );
        assert_eq!(
            rules(&tool("Read", &["/etc/hosts", "/etc/passwd"], None)),
            ["Read(//etc/**)"]
        );
        assert_eq!(
            rules(&tool("WebFetch", &[], Some("https://u:p@docs.rs:443/a?b"))),
            ["WebFetch(domain:docs.rs)"]
        );
        assert_eq!(
            rules(&tool("mcp__github__create_issue", &[], None)),
            ["mcp__github__create_issue"]
        );
    }

    fn web(url: &str) -> Request {
        Request {
            tool: "WebFetch".into(),
            url: Some(url.into()),
            ..Request::default()
        }
    }

    /// A remembered host is the one the matcher compares: lower case, and an IPv6
    /// address without its brackets and port.
    #[test]
    fn remembered_hosts_match_their_urls() {
        for (url, rule, again) in [
            (
                "https://Docs.RS/a",
                "WebFetch(domain:docs.rs)",
                "https://docs.rs/b",
            ),
            (
                "http://[::1]:8080/x",
                "WebFetch(domain:::1)",
                "http://[::1]:9000/y",
            ),
        ] {
            assert_eq!(rules(&web(url)), [rule], "{url}");
            let r = Rule::parse(rule).unwrap();
            assert!(r.matches_url(again), "{rule} matches {again}");
        }
    }

    /// A remembered read rule for a folder outside the workspace matches the next read
    /// there, also with Windows paths.
    #[cfg(windows)]
    #[test]
    fn remembered_windows_read_rule_matches() {
        let read = Request {
            tool: "Read".into(),
            paths: vec![PathBuf::from(r"C:\Users\al\notes\a.txt")],
            ..Request::default()
        };
        let rules = rules(&read);
        assert_eq!(rules, ["Read(//C:/Users/al/notes/**)"]);
        let r = Rule::parse(&rules[0]).unwrap();
        assert!(r.matches_path(
            Path::new(r"C:\Users\al\notes\b.txt"),
            Path::new(r"C:\work"),
            Path::new(r"C:\Users\al"),
        ));
    }

    #[test]
    fn allow_keeps_the_file_and_adds_each_rule_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".openchef/settings.local.toml");
        allow(&path, &["Bash(npm test:*)".into()]).unwrap();
        std::fs::write(
            &path,
            "# mine\n[permissions]\ndefaultMode = \"manual\" # keep\nallow = [\"Bash(npm test:*)\"]\ndeny = [\"Bash(rm:*)\"]\n",
        )
        .unwrap();
        allow(&path, &["Bash(npm test:*)".into(), "Edit".into()]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# mine") && text.contains("# keep"), "{text}");
        let policy = crate::load(None, Some(dir.path())).unwrap();
        let raw: Vec<&str> = policy.allow.iter().map(|r| r.raw.as_str()).collect();
        assert_eq!(raw, ["Bash(npm test:*)", "Edit"]);
        assert_eq!(policy.deny.len(), 1);
    }

    #[test]
    fn allow_refuses_bad_rules_and_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        assert!(matches!(
            allow(&path, &["Bash(".into()]),
            Err(Error::BadRule { .. })
        ));
        assert!(!path.exists(), "nothing written for a bad rule");
        std::fs::write(&path, "[permissions]\nallow = \"Bash\"\n").unwrap();
        assert!(matches!(
            allow(&path, &["Edit".into()]),
            Err(Error::Settings { .. })
        ));
    }

    #[test]
    fn everything_parses() {
        for r in EVERYTHING {
            Rule::parse(r).unwrap();
        }
    }
}
