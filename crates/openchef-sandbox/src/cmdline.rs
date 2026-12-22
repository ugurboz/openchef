//! Windows command lines: the helper receives the command as parsed arguments and must
//! hand `CreateProcessW` one string. It builds it as `openchef-procs` does, so a command
//! line is the same with and without the sandbox: quoted with the rules `std::process`
//! uses, and verbatim for `cmd.exe`. It looks the program up itself, so
//! `CreateProcessW` never searches the current directory.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use crate::Error;

const QUOTE: u16 = b'"' as u16;
const BACKSLASH: u16 = b'\\' as u16;
const SPACE: u16 = b' ' as u16;
const TAB: u16 = b'\t' as u16;

/// Appends `arg` quoted the way the Microsoft C runtime parses it back: quotes around
/// an empty argument or one with a space or tab, a backslash before every `"`, and the
/// backslashes that precede a `"` (or the closing quote) doubled.
fn push_arg(out: &mut Vec<u16>, arg: &OsStr, always_quote: bool) {
    let wide: Vec<u16> = arg.encode_wide().collect();
    let quote = always_quote || wide.is_empty() || wide.iter().any(|&c| c == SPACE || c == TAB);
    if quote {
        out.push(QUOTE);
    }
    let mut backslashes = 0usize;
    for c in wide {
        if c == BACKSLASH {
            backslashes += 1;
        } else {
            if c == QUOTE {
                out.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = 0;
        }
        out.push(c);
    }
    if quote {
        out.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        out.push(QUOTE);
    }
}

/// The command line for `program` and `args`, NUL-terminated for `CreateProcessW`.
/// The program is always quoted, like `std` does, so a path with spaces stays one word.
/// Arguments to `cmd.exe` stay as the caller quoted them.
///
/// # Errors
///
/// [`Error::Helper`] for a program with a `"` or anything with a NUL.
pub(crate) fn command_line(program: &Path, args: &[OsString]) -> Result<Vec<u16>, Error> {
    if program.as_os_str().encode_wide().any(|c| c == QUOTE) {
        return Err(Error::Helper(format!(
            "command line: program {} contains a quote",
            program.display()
        )));
    }
    let mut out = Vec::new();
    push_arg(&mut out, program.as_os_str(), true);
    let verbatim = openchef_procs::is_cmd_exe(program);
    for a in args {
        out.push(SPACE);
        if verbatim {
            out.extend(a.encode_wide());
        } else {
            push_arg(&mut out, a, false);
        }
    }
    if out.contains(&0) {
        return Err(Error::Helper(
            "command line: an argument contains NUL".into(),
        ));
    }
    out.push(0);
    Ok(out)
}

/// The executable `program` names: as given when it has a directory part, else the
/// first match on `path` (the `PATH` value). A name without an extension also matches
/// `name.exe` and `name.com`, as in `std`.
///
/// # Errors
///
/// [`Error::Helper`] when nothing matches; [`Error::Unavailable`] for a batch file
/// ([`refuse_batch`]).
pub(crate) fn resolve(program: &Path, path: Option<&OsStr>) -> Result<PathBuf, Error> {
    let found = find(program, path)
        .ok_or_else(|| Error::Helper(format!("{}: program not found", program.display())))?;
    refuse_batch(&found)?;
    Ok(found)
}

/// What `wrap` checks before the helper exists: the program `spec` would start is not a
/// batch file. A relative program with a directory part is looked up in `dir`, the
/// helper's working directory. A program that is not found is left to the helper.
///
/// # Errors
///
/// [`Error::Unavailable`] for a batch file.
pub(crate) fn check_program(
    program: &Path,
    path: Option<&OsStr>,
    dir: Option<&Path>,
) -> Result<(), Error> {
    let program = match dir {
        Some(dir) if program.is_relative() && program.components().count() > 1 => dir.join(program),
        Some(_) | None => program.to_path_buf(),
    };
    refuse_batch(&find(&program, path).unwrap_or(program))
}

/// The first existing candidate for `program`.
fn find(program: &Path, path: Option<&OsStr>) -> Option<PathBuf> {
    if program.components().count() > 1 || program.is_absolute() {
        candidates(program).into_iter().find(|p| p.is_file())
    } else {
        // A relative entry (`.`, or the empty one in `a;;b`) would search the working
        // directory, which the confined command can write.
        path.map(std::env::split_paths)
            .into_iter()
            .flatten()
            .filter(|dir| dir.is_absolute())
            .flat_map(|dir| candidates(&dir.join(program)))
            .find(|p| p.is_file())
    }
}

/// Whether `program` names a batch file as `CreateProcessW` sees it: Win32 path
/// normalization drops trailing dots and spaces, so `x.bat.` and `x.cmd ` run as batch
/// files too (the check `std` makes since CVE-2024-24576).
fn is_batch(program: &Path) -> bool {
    let Some(name) = program.file_name() else {
        return false;
    };
    let name = name.to_string_lossy();
    Path::new(name.trim_end_matches(['.', ' ']))
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("bat") || e.eq_ignore_ascii_case("cmd"))
}

/// Refuses a `.bat` or `.cmd` program: `CreateProcessW` would run it through `cmd.exe`,
/// which re-parses the arguments with other rules and no escaping.
fn refuse_batch(program: &Path) -> Result<(), Error> {
    if is_batch(program) {
        return Err(Error::Unavailable(format!(
            "{}: batch files cannot run sandboxed (cmd.exe would re-parse their \
             arguments unescaped); start cmd.exe /d /c with the script instead",
            program.display()
        )));
    }
    Ok(())
}

/// `p` itself when it has an extension, else `p.exe`, `p.com` and `p`.
fn candidates(p: &Path) -> Vec<PathBuf> {
    if p.extension().is_some() {
        return vec![p.to_path_buf()];
    }
    let with = |ext: &str| {
        let mut s = p.as_os_str().to_os_string();
        s.push(ext);
        PathBuf::from(s)
    };
    vec![with(".exe"), with(".com"), p.to_path_buf()]
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::path::Path;

    use super::{check_program, command_line, is_batch, resolve};

    fn line(args: &[&str]) -> String {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let mut wide = command_line(Path::new(r"C:\Program Files\x.exe"), &args)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(wide.pop(), Some(0), "NUL-terminated");
        String::from_utf16(&wide).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn quoting_matches_the_c_runtime() {
        let p = r#""C:\Program Files\x.exe""#;
        assert_eq!(line(&[]), p);
        assert_eq!(line(&["a", "b c", ""]), format!(r#"{p} a "b c" """#));
        assert_eq!(line(&[r#"say "hi""#]), format!(r#"{p} "say \"hi\"""#));
        assert_eq!(line(&[r"a\b"]), format!(r"{p} a\b"));
        assert_eq!(line(&[r"a\"]), format!(r"{p} a\"));
        assert_eq!(line(&[r"a b\"]), format!(r#"{p} "a b\\""#));
        assert_eq!(line(&[r#"a\"b"#]), format!(r#"{p} a\\\"b"#));
        assert_eq!(
            line(&["/d", "/s", "/c", "echo x > out.txt"]),
            format!(r#"{p} /d /s /c "echo x > out.txt""#)
        );
        assert!(command_line(Path::new("a\"b"), &[]).is_err());
        assert!(command_line(Path::new("x"), &[OsString::from("a\0b")]).is_err());
    }

    /// The quoting round-trips through the parser every Windows program uses.
    #[test]
    fn quoting_round_trips_through_the_c_runtime() {
        use std::os::windows::ffi::OsStringExt as _;
        use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

        let owned: Vec<OsString> = [
            "",
            "a b",
            r#"q"uote"#,
            r"tail\",
            r#"both \""#,
            "\t",
            r"\\server\x y\",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        let wide =
            command_line(Path::new(r"C:\x y\p.exe"), &owned).unwrap_or_else(|e| panic!("{e}"));
        let mut n = 0i32;
        // SAFETY: `wide` is NUL-terminated; `n` is a valid out pointer.
        let argv = unsafe { CommandLineToArgvW(wide.as_ptr(), &raw mut n) };
        assert!(!argv.is_null());
        let parsed: Vec<OsString> = (0..usize::try_from(n).unwrap_or(0))
            // SAFETY: `argv` holds `n` NUL-terminated strings.
            .map(|i| OsString::from_wide(unsafe { crate::appcontainer::wide_str(*argv.add(i)) }))
            .collect();
        // SAFETY: allocated by CommandLineToArgvW, freed once.
        let _freed = unsafe { LocalFree(argv as HLOCAL) };
        assert_eq!(parsed[0], OsString::from(r"C:\x y\p.exe"));
        assert_eq!(&parsed[1..], &owned[..]);
    }

    #[test]
    fn lookup_on_path() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(bin.join("tool.exe"), "").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(bin.join("shim.cmd"), "").unwrap_or_else(|e| panic!("{e}"));
        let path = std::env::join_paths([dir.path().join("missing"), bin.clone()])
            .unwrap_or_else(|e| panic!("{e}"));
        let found = resolve(Path::new("tool"), Some(&path)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(found, bin.join("tool.exe"));
        assert_eq!(
            resolve(&bin.join("tool"), None).unwrap_or_else(|e| panic!("{e}")),
            bin.join("tool.exe"),
            "a path is used as given, with .exe added"
        );
        assert!(resolve(Path::new("nope"), Some(&path)).is_err());
        let batch = resolve(Path::new("shim.cmd"), Some(&path));
        assert!(batch.is_err_and(|e| e.to_string().contains("batch")));
        // Like `std`, a bare name never matches a batch file.
        assert!(
            resolve(Path::new("shim"), Some(&path))
                .is_err_and(|e| !e.to_string().contains("batch"))
        );
    }

    /// Win32 drops trailing dots and spaces, so each of these runs a batch file.
    #[test]
    fn batch_files_are_recognized_as_windows_opens_them() {
        for p in [
            r"C:\d\x.bat",
            r"C:\d\x.CMD",
            r"C:\d\x.bat.",
            r"C:\d\x.bat. .",
            r"C:\d\x.cmd ",
            "x.Bat",
        ] {
            assert!(is_batch(Path::new(p)), "{p}");
        }
        for p in [
            r"C:\d\x.exe",
            r"C:\d\bat",
            r"C:\d\xbat",
            r"C:\d.bat\x.exe",
            r"C:\d\x.batch",
            "",
        ] {
            assert!(!is_batch(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn a_relative_path_entry_is_not_searched() {
        // Unit tests run in the crate's directory, which holds `Cargo.toml`.
        assert!(Path::new("Cargo.toml").is_file(), "control");
        let cwd = std::env::current_dir().unwrap_or_else(|e| panic!("{e}"));
        let absolute = cwd.into_os_string();
        assert!(
            resolve(Path::new("Cargo.toml"), Some(&absolute)).is_ok(),
            "control"
        );
        for relative in [".", ";", r".\"] {
            assert!(
                resolve(Path::new("Cargo.toml"), Some(OsStr::new(relative))).is_err(),
                "PATH {relative:?} must not search the working directory"
            );
        }
    }

    #[test]
    fn wrap_refuses_batch_programs() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(bin.join("tool.exe"), "").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(bin.join("shim.cmd"), "").unwrap_or_else(|e| panic!("{e}"));
        let path = bin.clone().into_os_string();
        let batch = |p: &str, dir: Option<&Path>| {
            check_program(Path::new(p), Some(&path), dir)
                .is_err_and(|e| e.to_string().contains("batch"))
        };
        assert!(batch("shim.cmd", None), "found on PATH");
        assert!(
            batch(r"bin\shim.cmd", Some(dir.path())),
            "relative to the helper's dir"
        );
        assert!(batch(r"C:\missing\run.BAT", None), "by its extension alone");
        assert!(
            batch(r"C:\missing\run.bat.", None),
            "Win32 drops a trailing dot"
        );
        assert!(!batch("tool", None));
        assert!(!batch("shim", None), "not found: the helper reports it");
    }
}
