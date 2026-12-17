//! Which executable an adapter starts, shared with `openchef doctor` so the two cannot
//! disagree (S3, `docs/research/s3-windows.md` Part A).
//!
//! Adapters start native executables only. On Windows npm installs a CLI such as
//! `codex` as script shims (`codex.cmd`, `codex.ps1`) around a Node launcher, which
//! `std::process::Command` cannot start. Running the shim through `cmd /c` is not a
//! fallback: the Job Object and stdin EOF semantics (§5.1) are verified for native
//! executables only, and `.cmd` argument quoting is an injection risk. So a shim is
//! mapped to the native executable its npm package vendors, or refused.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::Error;

/// Why an agent CLI cannot be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramProblem {
    /// Nothing by that name on `PATH`.
    NotFound,
    /// Only a script shim was found, with no native executable behind it.
    ScriptShim {
        /// The shim that was found.
        shim: PathBuf,
    },
}

impl fmt::Display for ProgramProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("not installed (not found on PATH)"),
            Self::ScriptShim { shim } => write!(
                f,
                "only a script shim was found ({}) and no native executable behind it; \
                 reinstall the CLI or put its native executable first on PATH",
                shim.display()
            ),
        }
    }
}

/// Resolves `binary` to the executable that will be started: a bare name is looked up
/// on `PATH` (on Windows a native `.exe`/`.com`, or the native executable behind an
/// npm script shim); a path is kept, except that a script shim is mapped as well.
///
/// # Errors
///
/// [`ProgramProblem`] when no startable executable exists.
pub fn resolve_program(binary: &Path) -> Result<PathBuf, ProgramProblem> {
    Search::from_env().resolve(binary)
}

/// [`resolve_program`] for an adapter about to start `runtime`'s CLI.
pub(crate) fn start_program(runtime: &'static str, binary: &Path) -> Result<PathBuf, Error> {
    resolve_program(binary).map_err(|problem| Error::Start {
        runtime,
        message: format!("start {}: {problem}", binary.display()),
    })
}

/// What starts an ACP registry agent (D-095): a native executable, and on Windows the
/// script Node runs when the agent is an npm package of JavaScript only (#510).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    /// The native executable started.
    pub program: PathBuf,
    /// The entry script given to `program` before the agent's own arguments.
    pub script: Option<PathBuf>,
}

/// [`resolve_program`], and on Windows also an npm shim that only runs Node with a
/// script of its own package (Gemini CLI, Qwen Code): it starts as the native
/// `node.exe` with that script, never through `cmd /c` (#510). Only the ACP registry's
/// agents and Cursor CLI (#482) start this way; the other native runtimes keep
/// [`resolve_program`].
///
/// # Errors
///
/// [`ProgramProblem`] when neither a native executable nor such a shim exists.
pub fn resolve_launch(binary: &Path) -> Result<Launch, ProgramProblem> {
    Search::from_env().resolve_launch(binary)
}

/// [`resolve_launch`] for an ACP registry agent about to start.
pub(crate) fn start_launch(runtime: &'static str, binary: &Path) -> Result<Launch, Error> {
    resolve_launch(binary).map_err(|problem| Error::Start {
        runtime,
        message: format!("start {}: {problem}", binary.display()),
    })
}

/// Script shim extensions, lower case.
const SHIM_EXTENSIONS: [&str; 3] = ["cmd", "bat", "ps1"];
/// Native executable extensions on Windows, in lookup order.
const NATIVE_EXTENSIONS: [&str; 2] = ["exe", "com"];

/// A `PATH` lookup. `windows` selects the Windows rules, so that they are tested on
/// every OS.
#[derive(Debug, Clone)]
struct Search {
    dirs: Vec<PathBuf>,
    windows: bool,
    /// The Rust target triple npm packages vendor their binaries under.
    triple: &'static str,
}

impl Search {
    fn from_env() -> Self {
        Self {
            dirs: std::env::var_os("PATH")
                .map_or_else(Vec::new, |p| std::env::split_paths(&p).collect()),
            windows: cfg!(windows),
            triple: if cfg!(target_arch = "aarch64") {
                "aarch64-pc-windows-msvc"
            } else {
                "x86_64-pc-windows-msvc"
            },
        }
    }

    fn resolve(&self, binary: &Path) -> Result<PathBuf, ProgramProblem> {
        if binary.components().count() > 1 {
            return if self.windows && is_shim(binary) {
                self.native_behind(binary)
                    .ok_or_else(|| ProgramProblem::ScriptShim {
                        shim: binary.to_path_buf(),
                    })
            } else {
                Ok(binary.to_path_buf())
            };
        }
        let mut shim = None;
        for dir in &self.dirs {
            if !self.windows {
                let candidate = dir.join(binary);
                if is_unix_executable(&candidate) {
                    return Ok(candidate);
                }
                continue;
            }
            if let Some(native) = native_in(dir, binary) {
                return Ok(native);
            }
            for found in shims_in(dir, binary) {
                match self.native_behind(&found) {
                    Some(native) => return Ok(native),
                    None => {
                        shim.get_or_insert(found);
                    }
                }
            }
        }
        Err(shim.map_or(ProgramProblem::NotFound, |shim| {
            ProgramProblem::ScriptShim { shim }
        }))
    }

    fn resolve_launch(&self, binary: &Path) -> Result<Launch, ProgramProblem> {
        match self.resolve(binary) {
            Ok(program) => Ok(Launch {
                program,
                script: None,
            }),
            Err(ProgramProblem::ScriptShim { shim }) => self
                .node_behind(&shim)
                .ok_or(ProgramProblem::ScriptShim { shim }),
            Err(ProgramProblem::NotFound) => Err(ProgramProblem::NotFound),
        }
    }

    /// Node and the script an npm shim runs with it (`"%_prog%"  "%dp0%\node_modules\
    /// <package>\…\<entry>.js" %*`). Node is the `node.exe` beside the shim, as the shim
    /// itself prefers, or else the first on `PATH`. Cursor's shim runs the newest build
    /// beside it instead ([`newest_build`]).
    fn node_behind(&self, shim: &Path) -> Option<Launch> {
        let dir = shim.parent()?;
        if let Some(build) = newest_build(&dir.join("versions")) {
            return Some(build);
        }
        let text = std::fs::read(shim).ok()?;
        let script = dir.join(npm_script(&String::from_utf8_lossy(&text))?);
        if !script.is_file() {
            return None;
        }
        let beside = dir.join("node.exe");
        let program = if beside.is_file() {
            beside
        } else {
            self.dirs
                .iter()
                .find_map(|d| native_in(d, Path::new("node")))?
        };
        Some(Launch {
            program,
            script: Some(script),
        })
    }

    /// The native executable an npm script shim launches: the `.exe` the shim runs
    /// itself (OpenCode's `bin\opencode.exe`), or else the shim names its package
    /// (`node_modules\<package>\…`), and the package, or one of its own dependencies,
    /// vendors `vendor\<triple>\bin\<name>.exe`.
    fn native_behind(&self, shim: &Path) -> Option<PathBuf> {
        let dir = shim.parent()?;
        let exe = Path::new(shim.file_stem()?).with_extension("exe");
        let text = std::fs::read(shim).ok()?;
        let text = String::from_utf8_lossy(&text);
        if let Some(target) = npm_exe(&text).map(|t| dir.join(t))
            && target.is_file()
        {
            return Some(target);
        }
        let package = dir.join(npm_package(&text)?);
        let vendored = |root: &Path| root.join("vendor").join(self.triple).join("bin").join(&exe);
        std::iter::once(vendored(&package))
            .chain(dependencies(&package).iter().map(|d| vendored(d)))
            .find(|c| c.is_file())
    }
}

/// What Cursor CLI's Windows shim starts (#482): `node.exe` with `index.js` of the
/// newest `versions\<YYYY.MM.DD[-HH-MM-SS]-commit>` folder. The shim itself runs them
/// through PowerShell, which an adapter never starts.
fn newest_build(versions: &Path) -> Option<Launch> {
    let newest = read_dirs(versions)
        .into_iter()
        .filter_map(|d| Some((build_date(d.file_name()?.to_str()?)?, d)))
        .max()?
        .1;
    let (program, script) = (newest.join("node.exe"), newest.join("index.js"));
    (program.is_file() && script.is_file()).then_some(Launch {
        program,
        script: Some(script),
    })
}

/// The date, and the time when it has one, in a Cursor CLI build's name
/// (`2026.12.10-bbb5732`, `2026.12.10-09-30-00-bbb5732`); `None` for another name.
fn build_date(name: &str) -> Option<Vec<u32>> {
    let (date, rest) = name.split_once('-')?;
    let (time, commit) = rest.rsplit_once('-').unwrap_or(("", rest));
    let numbers = |text: &str, sep: char| -> Option<Vec<u32>> {
        text.split(sep).map(|n| n.parse().ok()).collect()
    };
    let mut key = numbers(date, '.').filter(|d| d.len() == 3 && d[0] >= 2000)?;
    if !time.is_empty() {
        key.extend(numbers(time, '-').filter(|t| t.len() == 3)?);
    }
    let is_commit = !commit.is_empty() && commit.chars().all(|c| c.is_ascii_hexdigit());
    is_commit.then_some(key)
}

/// A native executable named `binary` in `dir` (Windows rules).
fn native_in(dir: &Path, binary: &Path) -> Option<PathBuf> {
    if binary.extension().is_some() {
        let candidate = dir.join(binary);
        return (has_extension(&candidate, &NATIVE_EXTENSIONS) && candidate.is_file())
            .then_some(candidate);
    }
    NATIVE_EXTENSIONS
        .iter()
        .map(|ext| dir.join(binary).with_extension(ext))
        .find(|c| c.is_file())
}

/// The shims named `binary` in `dir`, in extension order.
fn shims_in(dir: &Path, binary: &Path) -> Vec<PathBuf> {
    if binary.extension().is_some() {
        let candidate = dir.join(binary);
        return if is_shim(&candidate) && candidate.is_file() {
            vec![candidate]
        } else {
            Vec::new()
        };
    }
    SHIM_EXTENSIONS
        .iter()
        .map(|ext| dir.join(binary).with_extension(ext))
        .filter(|c| c.is_file())
        .collect()
}

fn is_shim(path: &Path) -> bool {
    has_extension(path, &SHIM_EXTENSIONS)
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| extensions.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// The package directory, relative to the shim's directory, that an npm shim runs:
/// the first `node_modules\<name>` or `node_modules\@scope\<name>` in its text.
fn npm_package(shim: &str) -> Option<PathBuf> {
    let start = shim.find("node_modules")?;
    let mut parts = shim[start..]
        .split(['\\', '/'])
        .map(|p| p.trim_matches(|c: char| c == '"' || c == '\''));
    let mut package = PathBuf::from(parts.next()?);
    let name = parts.next().filter(|n| !n.is_empty())?;
    package.push(name);
    if name.starts_with('@') {
        package.push(parts.next().filter(|n| !n.is_empty())?);
    }
    Some(package)
}

/// The `.exe`, relative to the shim's directory, that an npm shim runs directly: the
/// first `node_modules\…\<name>.exe` in its text, without `..`.
fn npm_exe(shim: &str) -> Option<PathBuf> {
    let start = shim.find("node_modules")?;
    let path = shim[start..]
        .split(|c: char| c == '"' || c == '\'' || c.is_whitespace())
        .next()?;
    let path = PathBuf::from_iter(path.split(['\\', '/']));
    let is_exe = has_extension(&path, &["exe"]);
    let escapes = path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir));
    (is_exe && !escapes).then_some(path)
}

/// The script, relative to the shim's directory, that an npm `.cmd` shim runs with Node:
/// the `"%_prog%"  "%dp0%\node_modules\…\<entry>.js"` line, without `..`. A shim that
/// gives Node options first (a `#!/usr/bin/env -S node --flag` package) is not mapped:
/// they would be lost.
fn npm_script(shim: &str) -> Option<PathBuf> {
    let rest = shim.split("\"%_prog%\"").nth(1)?.trim_start();
    let path = rest.strip_prefix("\"%dp0%\\")?.split('"').next()?;
    let path = PathBuf::from_iter(path.split(['\\', '/']));
    let starts_in_modules = path
        .components()
        .next()
        .is_some_and(|c| c.as_os_str() == "node_modules");
    let is_script = has_extension(&path, &["js", "mjs", "cjs"]);
    let escapes = path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir));
    (starts_in_modules && is_script && !escapes).then_some(path)
}

/// The packages installed under `package\node_modules` (scoped ones included).
fn dependencies(package: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in read_dirs(&package.join("node_modules")) {
        let scoped = entry
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('@'));
        if scoped {
            found.extend(read_dirs(&entry));
        } else {
            found.push(entry);
        }
    }
    found.sort();
    found
}

/// The subdirectories of `dir`; none when it cannot be read.
fn read_dirs(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map_or_else(
        |_| Vec::new(),
        |entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        },
    )
}

fn is_unix_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::path::{Path, PathBuf};

    use super::{Launch, ProgramProblem, Search, build_date, npm_exe, npm_package, npm_script};

    const TRIPLE: &str = "x86_64-pc-windows-msvc";

    /// The `codex.cmd` npm writes (codex-cli 0.172.0), trimmed to what matters.
    const CODEX_CMD: &str = "@ECHO off\r\nSET dp0=%~dp0\r\n\"%_prog%\"  \
        \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n";

    fn windows(dirs: &[&Path]) -> Search {
        Search {
            dirs: dirs.iter().map(|d| d.to_path_buf()).collect(),
            windows: true,
            triple: TRIPLE,
        }
    }

    fn touch(path: &Path, text: &str) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        path.to_path_buf()
    }

    /// A global npm install of codex: the shims and the vendored native binary in the
    /// platform package nested under `@openai/codex`.
    fn npm_codex(npm: &Path) -> PathBuf {
        touch(&npm.join("codex.cmd"), CODEX_CMD);
        touch(
            &npm.join("codex.ps1"),
            "& \"$basedir/node_modules/@openai/codex/bin/codex.js\"",
        );
        touch(
            &npm.join("node_modules/@openai/codex/bin/codex.js"),
            "// launcher",
        );
        touch(
            &npm.join(format!(
                "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/{TRIPLE}/bin/codex.exe"
            )),
            "MZ",
        )
    }

    #[test]
    fn npm_shim_resolves_to_the_vendored_exe() {
        let npm = tempfile::tempdir().unwrap();
        let exe = npm_codex(npm.path());
        let search = windows(&[npm.path()]);
        assert_eq!(search.resolve(Path::new("codex")).unwrap(), exe);
        let shim = npm.path().join("codex.cmd");
        assert_eq!(
            search.resolve(&shim).unwrap(),
            exe,
            "a shim given as a path"
        );
    }

    #[test]
    fn package_vendoring_its_own_binary() {
        let npm = tempfile::tempdir().unwrap();
        touch(
            &npm.path().join("tool.cmd"),
            "\"%dp0%\\node_modules\\tool\\bin\\tool.js\" %*",
        );
        let exe = touch(
            &npm.path()
                .join(format!("node_modules/tool/vendor/{TRIPLE}/bin/tool.exe")),
            "MZ",
        );
        assert_eq!(
            windows(&[npm.path()]).resolve(Path::new("tool")).unwrap(),
            exe
        );
    }

    /// #477: OpenCode's shim (opencode-ai 1.19.6) runs the package's native `bin` itself.
    #[test]
    fn npm_shim_that_runs_an_exe_resolves_to_it() {
        let npm = tempfile::tempdir().unwrap();
        touch(
            &npm.path().join("opencode.cmd"),
            "@ECHO off\r\nGOTO start\r\n:start\r\nSETLOCAL\r\nCALL :find_dp0\r\n\
             \"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\"   %*\r\n",
        );
        touch(
            &npm.path().join("opencode.ps1"),
            "  & \"$basedir/node_modules/opencode-ai/bin/opencode.exe\"   $args\n",
        );
        let exe = touch(
            &npm.path().join("node_modules/opencode-ai/bin/opencode.exe"),
            "MZ",
        );
        let search = windows(&[npm.path()]);
        assert_eq!(search.resolve(Path::new("opencode")).unwrap(), exe);
        let ps1 = npm.path().join("opencode.ps1");
        assert_eq!(search.resolve(&ps1).unwrap(), exe, "the PowerShell shim");
    }

    #[test]
    fn npm_exe_paths() {
        let parts = |p: &[&str]| p.iter().collect::<PathBuf>();
        assert_eq!(
            npm_exe("\"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\" %*"),
            Some(parts(&[
                "node_modules",
                "opencode-ai",
                "bin",
                "opencode.exe"
            ]))
        );
        assert_eq!(npm_exe(CODEX_CMD), None, "a JavaScript launcher");
        assert_eq!(
            npm_exe("\"%dp0%\\node_modules\\..\\..\\evil.exe\""),
            None,
            "a path out of node_modules"
        );
        assert_eq!(npm_exe("@ECHO off"), None);
    }

    /// The `qwen.cmd` npm writes (Qwen Code 0.30.0), trimmed to what matters.
    const QWEN_CMD: &str = "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  \
        SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n\
        endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \
        \"%dp0%\\node_modules\\@qwen-code\\qwen-code\\cli-entry.js\" %*\r\n";

    /// #510: an agent of JavaScript only starts as Node with its entry script, Node
    /// taken from `PATH`; the native runtimes' lookup still refuses the shim.
    #[test]
    fn npm_javascript_shim_launches_node_with_its_script() {
        let npm = tempfile::tempdir().unwrap();
        let nodejs = tempfile::tempdir().unwrap();
        let shim = touch(&npm.path().join("qwen.cmd"), QWEN_CMD);
        let script = touch(
            &npm.path()
                .join("node_modules/@qwen-code/qwen-code/cli-entry.js"),
            "// entry",
        );
        let node = touch(&nodejs.path().join("node.exe"), "MZ");
        let search = windows(&[npm.path(), nodejs.path()]);
        let expected = Launch {
            program: node,
            script: Some(script),
        };
        assert_eq!(search.resolve_launch(Path::new("qwen")).unwrap(), expected);
        assert_eq!(
            search.resolve_launch(&shim).unwrap(),
            expected,
            "the shim as a path"
        );
        assert_eq!(
            search.resolve(Path::new("qwen")).unwrap_err(),
            ProgramProblem::ScriptShim { shim }
        );
    }

    /// #482: Cursor CLI's shim starts as the newest build's own Node with its script;
    /// other folders in `versions` are not builds.
    #[test]
    fn cursor_shim_launches_its_newest_build() {
        let dir = tempfile::tempdir().unwrap();
        let shim = touch(&dir.path().join("cursor-agent.cmd"), "@echo off\r\n");
        touch(&dir.path().join("versions/promote-staged.cmd"), "");
        for name in [
            "2026.9.30-aaaaaaa",
            "2026.12.10-bbb5732",
            "2026.12.9-23-59-59-ccccccc",
            "staged",
        ] {
            touch(
                &dir.path().join("versions").join(name).join("node.exe"),
                "MZ",
            );
            touch(&dir.path().join("versions").join(name).join("index.js"), "");
        }
        let build = dir.path().join("versions").join("2026.12.10-bbb5732");
        let expected = Launch {
            program: build.join("node.exe"),
            script: Some(build.join("index.js")),
        };
        let search = windows(&[dir.path()]);
        let found = search.resolve_launch(Path::new("cursor-agent")).unwrap();
        assert_eq!(found, expected);
        std::fs::remove_file(build.join("index.js")).unwrap();
        assert_eq!(
            search.resolve_launch(&shim).unwrap_err(),
            ProgramProblem::ScriptShim { shim },
            "a broken build is refused, never replaced by an older one"
        );
    }

    #[test]
    fn cursor_build_names() {
        assert_eq!(build_date("2026.12.10-bbb5732"), Some(vec![2026, 12, 10]));
        assert_eq!(
            build_date("2026.12.10-09-30-00-bbb5732"),
            Some(vec![2026, 12, 10, 9, 30, 0])
        );
        for name in [
            "2.0.15",
            "2026.12.10",
            "2026.12-bbb5732",
            "staged-1",
            "2026.12.10-x",
        ] {
            assert_eq!(build_date(name), None, "{name}");
        }
    }

    /// The shim prefers a `node.exe` beside itself, as npm's own shim does.
    #[test]
    fn node_beside_the_shim_wins() {
        let npm = tempfile::tempdir().unwrap();
        let nodejs = tempfile::tempdir().unwrap();
        touch(&npm.path().join("qwen.cmd"), QWEN_CMD);
        touch(
            &npm.path()
                .join("node_modules/@qwen-code/qwen-code/cli-entry.js"),
            "// entry",
        );
        let beside = touch(&npm.path().join("node.exe"), "MZ");
        touch(&nodejs.path().join("node.exe"), "MZ");
        let search = windows(&[nodejs.path(), npm.path()]);
        assert_eq!(
            search.resolve_launch(Path::new("qwen")).unwrap().program,
            beside
        );
    }

    #[test]
    fn javascript_shim_without_node_or_script_is_refused() {
        let npm = tempfile::tempdir().unwrap();
        let shim = touch(&npm.path().join("qwen.cmd"), QWEN_CMD);
        let search = windows(&[npm.path()]);
        let refused = ProgramProblem::ScriptShim { shim: shim.clone() };
        assert_eq!(
            search.resolve_launch(Path::new("qwen")).unwrap_err(),
            refused,
            "no script"
        );
        touch(
            &npm.path()
                .join("node_modules/@qwen-code/qwen-code/cli-entry.js"),
            "// entry",
        );
        assert_eq!(
            search.resolve_launch(Path::new("qwen")).unwrap_err(),
            refused,
            "no Node"
        );
    }

    /// A native program needs no Node: the launch is the program alone.
    #[test]
    fn native_program_launches_alone() {
        let npm = tempfile::tempdir().unwrap();
        let exe = npm_codex(npm.path());
        let search = windows(&[npm.path()]);
        assert_eq!(
            search.resolve_launch(Path::new("codex")).unwrap(),
            Launch {
                program: exe,
                script: None
            }
        );
    }

    #[test]
    fn npm_script_paths() {
        let parts = |p: &[&str]| p.iter().collect::<PathBuf>();
        assert_eq!(
            npm_script(QWEN_CMD),
            Some(parts(&[
                "node_modules",
                "@qwen-code",
                "qwen-code",
                "cli-entry.js"
            ]))
        );
        assert_eq!(
            npm_script(CODEX_CMD),
            Some(parts(&[
                "node_modules",
                "@openai",
                "codex",
                "bin",
                "codex.js"
            ]))
        );
        assert_eq!(
            npm_script("\"%_prog%\" --no-warnings \"%dp0%\\node_modules\\t\\t.js\" %*"),
            None,
            "Node options first"
        );
        assert_eq!(
            npm_script("\"%_prog%\"  \"%dp0%\\node_modules\\..\\..\\evil.js\" %*"),
            None,
            "a path out of node_modules"
        );
        assert_eq!(
            npm_script("\"%_prog%\"  \"%dp0%\\node_modules\\opencode-ai\\bin\\opencode.exe\""),
            None,
            "not a script"
        );
        assert_eq!(npm_script("@ECHO off"), None);
    }

    #[test]
    fn shim_without_its_package_is_a_clear_error() {
        let npm = tempfile::tempdir().unwrap();
        let shim = touch(&npm.path().join("codex.cmd"), CODEX_CMD);
        let err = windows(&[npm.path()])
            .resolve(Path::new("codex"))
            .unwrap_err();
        assert_eq!(err, ProgramProblem::ScriptShim { shim: shim.clone() });
        let text = err.to_string();
        assert!(
            text.contains("script shim") && text.contains(&shim.display().to_string()),
            "{text}"
        );
    }

    #[test]
    fn native_exe_wins_over_a_shim() {
        let npm = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        touch(&npm.path().join("claude.cmd"), CODEX_CMD);
        let exe = touch(&bin.path().join("claude.exe"), "MZ");
        let search = windows(&[npm.path(), bin.path()]);
        assert_eq!(search.resolve(Path::new("claude")).unwrap(), exe);
    }

    #[test]
    fn first_path_dir_with_a_native_exe_wins() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let first = touch(&a.path().join("agy.exe"), "MZ");
        touch(&b.path().join("agy.exe"), "MZ");
        let search = windows(&[a.path(), b.path()]);
        assert_eq!(search.resolve(Path::new("agy")).unwrap(), first);
    }

    #[test]
    fn missing_everywhere_is_not_found() {
        let empty = tempfile::tempdir().unwrap();
        let search = windows(&[empty.path()]);
        assert_eq!(
            search.resolve(Path::new("codex")).unwrap_err(),
            ProgramProblem::NotFound
        );
        assert_eq!(
            ProgramProblem::NotFound.to_string(),
            "not installed (not found on PATH)"
        );
    }

    #[test]
    fn a_path_that_is_not_a_shim_is_kept() {
        let search = windows(&[]);
        let path = Path::new("some/dir/fake-codex");
        assert_eq!(search.resolve(path).unwrap(), path);
    }

    #[test]
    fn npm_package_names() {
        assert_eq!(
            npm_package(CODEX_CMD),
            Some(PathBuf::from("node_modules").join("@openai").join("codex"))
        );
        assert_eq!(
            npm_package("$basedir/node_modules/tool/bin/tool.js"),
            Some(PathBuf::from("node_modules").join("tool"))
        );
        assert_eq!(npm_package("@ECHO off"), None);
    }

    #[cfg(unix)]
    #[test]
    fn unix_looks_for_an_executable_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        touch(&a.path().join("codex"), "not executable");
        let exe = touch(&b.path().join("codex"), "#!/bin/sh\n");
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let search = Search {
            dirs: vec![a.path().to_path_buf(), b.path().to_path_buf()],
            windows: false,
            triple: TRIPLE,
        };
        assert_eq!(search.resolve(Path::new("codex")).unwrap(), exe);
    }

    /// The real lookup on Windows: a fake npm layout on `PATH` resolves to its exe.
    #[cfg(windows)]
    #[test]
    fn windows_resolve_program_uses_path() {
        let npm = tempfile::tempdir().unwrap();
        let exe = npm_codex(npm.path());
        let search = super::Search {
            dirs: vec![npm.path().to_path_buf()],
            ..super::Search::from_env()
        };
        assert_eq!(search.resolve(Path::new("codex")).unwrap(), exe);
    }
}
