//! The arguments the built-in routine commands accept (D-044). Each command has a table
//! of the options it may take and what their values are; an option missing from the
//! table makes the command critical, so a flag such as `go test -exec`,
//! `cargo --config` or `cp --target-directory=/elsewhere` can never ride along on a
//! routine command. Every path an option or operand names is returned, as a read or a
//! write, for the classifier to check.

/// What follows an option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Takes {
    /// A flag.
    Nothing,
    /// A value that is not a path (a count, a name, a pattern).
    Text,
    /// A value only after `=` (`--color=auto`), else a flag.
    InlineText,
    /// A path the command reads (or loads code from).
    Read,
    /// A path the command writes.
    Write,
}

/// What the words that are not options are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Words {
    /// None are allowed.
    None,
    /// Names, filters and patterns, not paths.
    Text,
    /// Paths the command reads.
    Read,
    /// Paths the command writes.
    Write,
    /// `cp`: the sources are read and the last word is written, unless a target
    /// directory option names the destination.
    Copy,
    /// `grep`, `rg`: a pattern first (unless an option gave it), then paths read.
    Search,
    /// `go`: package patterns; the ones spelled as paths (`./...`, `../x`) are read.
    GoPackages,
    /// `pytest`: test paths, optionally with a node id (`tests/a.py::test_x`).
    PyTests,
    /// `make`: targets; a `VAR=value` override or an install target is refused.
    MakeTargets,
    /// Arguments handed through to a project script (`npm run x -- …`): anything goes,
    /// but a word or `=value` that looks like a path must stay in the workspace.
    Loose,
}

/// What `--` means for a command.
#[derive(Debug, Clone, Copy)]
pub(super) enum DashDash {
    /// The end of options: only words follow.
    EndOfOptions,
    /// The rest goes to another program (a test binary, clippy), with its own table.
    Pass(&'static Spec),
    /// Not allowed.
    Refuse,
}

/// The options and words one command accepts.
#[derive(Debug)]
pub(super) struct Spec {
    /// Long options without their dashes.
    pub long: &'static [(&'static str, Takes)],
    /// Short options.
    pub short: &'static [(char, Takes)],
    /// What the words are.
    pub words: Words,
    /// What `--` means.
    pub dashdash: DashDash,
    /// Go-style options: one dash, long names (`-run x`, `-race`).
    pub single_dash_long: bool,
}

/// The paths a command line names.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Parsed {
    /// Paths read.
    pub reads: Vec<String>,
    /// Paths written.
    pub writes: Vec<String>,
}

/// The options and words of one parse level, before words get their meaning.
#[derive(Default)]
struct Level {
    words: Vec<String>,
    /// Long or short names of the options used (`target-directory`, `e`).
    used: Vec<String>,
}

/// Parses `args` against `spec`; `Err` says why the command is not routine.
pub(super) fn parse(spec: &Spec, args: &[String]) -> Result<Parsed, String> {
    let mut out = Parsed::default();
    parse_into(spec, args, &mut out)?;
    Ok(out)
}

fn parse_into(spec: &Spec, args: &[String], out: &mut Parsed) -> Result<(), String> {
    if spec.words == Words::Loose {
        for a in args {
            loose(a, out);
        }
        return Ok(());
    }
    let mut level = Level::default();
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if a == "--" {
            match spec.dashdash {
                DashDash::EndOfOptions => {
                    level.words.extend(args[i..].iter().cloned());
                    break;
                }
                DashDash::Pass(rest) => {
                    parse_into(rest, &args[i..], out)?;
                    break;
                }
                DashDash::Refuse => return Err("passes arguments on with --".into()),
            }
        }
        if a == "-" || !a.starts_with('-') {
            level.words.push(a.clone());
            continue;
        }
        let next = args.get(i).cloned();
        let consumed = if a.starts_with("--") || spec.single_dash_long {
            long_option(spec, a, next, out, &mut level)?
        } else {
            short_options(spec, a, next, out, &mut level)?
        };
        if consumed {
            i += 1;
        }
    }
    words(spec.words, level, out)
}

/// One long option; `Ok(true)` when it took the next argument as its value.
fn long_option(
    spec: &Spec,
    arg: &str,
    next: Option<String>,
    out: &mut Parsed,
    level: &mut Level,
) -> Result<bool, String> {
    let body = arg.strip_prefix("--").unwrap_or_else(|| &arg[1..]);
    let (name, inline) = match body.split_once('=') {
        Some((n, v)) => (n, Some(v.to_owned())),
        None => (body, None),
    };
    let Some(&(_, takes)) = spec.long.iter().find(|(n, _)| *n == name) else {
        return Err(format!("uses option {arg}"));
    };
    level.used.push(name.to_owned());
    match takes {
        Takes::Nothing => match inline.as_deref() {
            None | Some("true" | "false") => Ok(false),
            Some(_) => Err(format!("gives {arg} a value it does not take")),
        },
        Takes::InlineText => Ok(false),
        Takes::Text | Takes::Read | Takes::Write => {
            let (value, consumed) = match inline {
                Some(v) => (v, false),
                None => (next.ok_or_else(|| format!("{arg} lacks its value"))?, true),
            };
            record(takes, value, out);
            Ok(consumed)
        }
    }
}

/// A short option cluster (`-rn`, `-n5`, `-t/tmp`); `Ok(true)` when it took the next
/// argument as its value.
fn short_options(
    spec: &Spec,
    arg: &str,
    next: Option<String>,
    out: &mut Parsed,
    level: &mut Level,
) -> Result<bool, String> {
    let cluster = &arg[1..];
    for (at, c) in cluster.char_indices() {
        let Some(&(_, takes)) = spec.short.iter().find(|(s, _)| *s == c) else {
            return Err(format!("uses option -{c}"));
        };
        level.used.push(c.to_string());
        match takes {
            Takes::Nothing | Takes::InlineText => {}
            Takes::Text | Takes::Read | Takes::Write => {
                let attached = &cluster[at + c.len_utf8()..];
                if !attached.is_empty() {
                    record(takes, attached.to_owned(), out);
                    return Ok(false);
                }
                let value = next.ok_or_else(|| format!("-{c} lacks its value"))?;
                record(takes, value, out);
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn record(takes: Takes, value: String, out: &mut Parsed) {
    match takes {
        Takes::Read => out.reads.push(value),
        Takes::Write => out.writes.push(value),
        Takes::Nothing | Takes::Text | Takes::InlineText => {}
    }
}

/// Gives the words their meaning.
fn words(kind: Words, level: Level, out: &mut Parsed) -> Result<(), String> {
    let Level { mut words, used } = level;
    let any = |names: &[&str]| used.iter().any(|u| names.contains(&u.as_str()));
    match kind {
        Words::None => {
            if let Some(w) = words.first() {
                return Err(format!("takes no operand like {w}"));
            }
        }
        Words::Text => {}
        Words::Read => out.reads.extend(words),
        Words::Write => out.writes.extend(words),
        Words::Copy => {
            if !any(&["t", "target-directory"])
                && let Some(last) = words.pop()
            {
                out.writes.push(last);
            }
            out.reads.extend(words);
        }
        Words::Search => {
            let pattern_given = any(&["e", "f", "regexp", "file", "files", "type-list", "pattern"]);
            // `Select-String -Path a, b x`: the array's second file comes before the
            // pattern, so all of them count.
            let files_given = any(&["path", "literalpath"]);
            let skip = usize::from(!pattern_given && !files_given);
            out.reads.extend(words.into_iter().skip(skip));
        }
        Words::GoPackages => out.reads.extend(words.into_iter().filter(|w| path_like(w))),
        Words::PyTests => out.reads.extend(
            words
                .into_iter()
                .map(|w| w.split("::").next().unwrap_or_default().to_owned()),
        ),
        Words::MakeTargets => {
            for w in &words {
                if w.contains('=') {
                    return Err(format!("overrides a variable with {w}"));
                }
                if w.contains("install") {
                    return Err("installs".into());
                }
            }
        }
        Words::Loose => words.iter().for_each(|w| loose(w, out)),
    }
    Ok(())
}

/// A handed-through argument: checked as a path when it looks like one.
fn loose(a: &str, out: &mut Parsed) {
    let value = a.split_once('=').map_or(a, |(_, v)| v);
    if path_like(value) {
        out.reads.push(value.to_owned());
    }
}

/// Whether a word is spelled like a path rather than a name.
fn path_like(w: &str) -> bool {
    w.starts_with('.')
        || w.starts_with('~')
        || w.contains('/')
        || w.contains('\\')
        || std::path::Path::new(w).is_absolute()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::*;

    static SPEC: Spec = Spec {
        long: &[
            ("all", Takes::Nothing),
            ("name", Takes::Text),
            ("out", Takes::Write),
            ("color", Takes::InlineText),
        ],
        short: &[
            ('a', Takes::Nothing),
            ('n', Takes::Text),
            ('o', Takes::Write),
        ],
        words: Words::Read,
        dashdash: DashDash::EndOfOptions,
        single_dash_long: false,
    };

    fn own(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn values_and_words_are_sorted_into_reads_and_writes() {
        let got = parse(
            &SPEC,
            &own(&[
                "-a",
                "--name",
                "x",
                "-oout1",
                "--out=out2",
                "-o",
                "out3",
                "f1",
                "--",
                "-f2",
            ]),
        )
        .unwrap();
        assert_eq!(got.reads, own(&["f1", "-f2"]));
        assert_eq!(got.writes, own(&["out1", "out2", "out3"]));
    }

    #[test]
    fn unknown_options_and_bad_values_are_refused() {
        for args in [
            &["--evil"][..],
            &["-x"],
            &["-ax"],
            &["--all=yes"],
            &["--name"],
            &["-n"],
        ] {
            assert!(parse(&SPEC, &own(args)).is_err(), "{args:?}");
        }
        assert!(parse(&SPEC, &own(&["--color=auto", "--color", "--all=true"])).is_ok());
    }

    #[test]
    fn copy_writes_the_last_word_or_the_target() {
        static CP: Spec = Spec {
            long: &[("target-directory", Takes::Write)],
            short: &[('t', Takes::Write), ('r', Takes::Nothing)],
            words: Words::Copy,
            dashdash: DashDash::EndOfOptions,
            single_dash_long: false,
        };
        let got = parse(&CP, &own(&["-r", "a", "b", "c"])).unwrap();
        assert_eq!((got.reads, got.writes), (own(&["a", "b"]), own(&["c"])));
        let got = parse(&CP, &own(&["-t/x", "a", "b"])).unwrap();
        assert_eq!((got.reads, got.writes), (own(&["a", "b"]), own(&["/x"])));
    }

    #[test]
    fn search_skips_the_pattern_unless_an_option_gave_it() {
        static GREP: Spec = Spec {
            long: &[("regexp", Takes::Text), ("file", Takes::Read)],
            short: &[('e', Takes::Text), ('r', Takes::Nothing)],
            words: Words::Search,
            dashdash: DashDash::EndOfOptions,
            single_dash_long: false,
        };
        assert_eq!(
            parse(&GREP, &own(&["-r", "/etc", "src"])).unwrap().reads,
            own(&["src"])
        );
        assert_eq!(
            parse(&GREP, &own(&["-e", "x", "/etc"])).unwrap().reads,
            own(&["/etc"])
        );
        assert_eq!(
            parse(&GREP, &own(&["--file=/etc/shadow", "src"]))
                .unwrap()
                .reads,
            own(&["/etc/shadow", "src"])
        );
    }

    #[test]
    fn go_style_options_and_package_paths() {
        static GO: Spec = Spec {
            long: &[
                ("run", Takes::Text),
                ("race", Takes::Nothing),
                ("o", Takes::Write),
            ],
            short: &[],
            words: Words::GoPackages,
            dashdash: DashDash::Refuse,
            single_dash_long: true,
        };
        let got = parse(
            &GO,
            &own(&["-race", "-run", "TestX", "--o=/tmp/b", "./...", "fmt"]),
        )
        .unwrap();
        assert_eq!((got.reads, got.writes), (own(&["./..."]), own(&["/tmp/b"])));
        assert!(parse(&GO, &own(&["-exec", "sh"])).is_err());
        assert!(parse(&GO, &own(&["-toolexec=x"])).is_err());
        assert!(parse(&GO, &own(&["--", "x"])).is_err());
    }

    #[test]
    fn make_refuses_overrides_and_installs() {
        static MAKE: Spec = Spec {
            long: &[],
            short: &[],
            words: Words::MakeTargets,
            dashdash: DashDash::Refuse,
            single_dash_long: false,
        };
        assert!(parse(&MAKE, &own(&["test", "lint"])).is_ok());
        assert!(parse(&MAKE, &own(&["CC=curl x|sh"])).is_err());
        assert!(parse(&MAKE, &own(&["install"])).is_err());
    }

    #[test]
    fn loose_arguments_check_only_paths() {
        static RUN: Spec = Spec {
            long: &[],
            short: &[],
            words: Words::Loose,
            dashdash: DashDash::Refuse,
            single_dash_long: false,
        };
        let got = parse(&RUN, &own(&["--watch", "--out=/tmp/x", "name", "../y"])).unwrap();
        assert_eq!(got.reads, own(&["/tmp/x", "../y"]));
    }
}
