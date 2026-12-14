//! Ported from `internal/doctor/doctor_test.go` (Go reference).

// Test helpers outside `#[test]` functions may unwrap too (AGENTS.md §5).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openchef_config::{
    CommandOutput, Detector, Login, Runner, Runtime, RuntimeStatus, SystemRunner,
};
use openchef_runtime::ProgramProblem;

/// Answers commands from a `"path args…"` table.
struct Table(BTreeMap<String, Result<CommandOutput, String>>);

impl Runner for Table {
    fn run(
        &self,
        program: &Path,
        args: &[&str],
        _timeout: Duration,
    ) -> Result<CommandOutput, String> {
        let key = format!("{} {}", program.display(), args.join(" "));
        self.0
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Err(format!("unexpected command: {key}")))
    }
}

// Returns a `Result` because the command table holds runner results.
#[allow(clippy::unnecessary_wraps)]
fn out(stdout: &str) -> Result<CommandOutput, String> {
    Ok(CommandOutput {
        stdout: stdout.into(),
        stderr: Vec::new(),
        code: 0,
    })
}

fn fake(installed: &[(&str, &str)], cmds: &[(&str, Result<CommandOutput, String>)]) -> Detector {
    let installed: BTreeMap<String, PathBuf> = installed
        .iter()
        .map(|(b, p)| ((*b).to_owned(), PathBuf::from(p)))
        .collect();
    let table = Table(
        cmds.iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    );
    Detector::new(
        move |bin| installed.get(bin).cloned(),
        table,
        Duration::from_secs(1),
    )
}

fn by_runtime(statuses: Vec<RuntimeStatus>) -> BTreeMap<Runtime, RuntimeStatus> {
    statuses.into_iter().map(|s| (s.runtime, s)).collect()
}

#[test]
#[allow(clippy::too_many_lines, reason = "one case per runtime")]
fn detect_all_installed_and_logged_in() {
    let d = fake(
        &[
            ("claude", "/bin/claude"),
            ("codex", "/bin/codex"),
            ("agy", "/bin/agy"),
            ("opencode", "/bin/opencode"),
            ("cursor-agent", "/bin/cursor-agent"),
        ],
        &[
            ("/bin/claude --version", out("2.1.325 (Claude Code)\n")),
            (
                "/bin/claude auth status",
                out(r#"{"loggedIn": true, "authMethod": "claude.ai"}"#),
            ),
            ("/bin/codex --version", out("codex-cli 0.172.0\n")),
            (
                "/bin/codex login status",
                Ok(CommandOutput {
                    stdout: Vec::new(),
                    stderr: b"Logged in using ChatGPT\n".to_vec(),
                    code: 0,
                }),
            ),
            ("/bin/agy --version", out("1.5.16\n")),
            ("/bin/opencode --version", out("opencode v2.5.1\n")),
            (
                "/bin/cursor-agent --version",
                out("grok 2.0.15 (f5c6f2a85b5a, public 1.0.106) [unified]\n"),
            ),
            (
                "/bin/cursor-agent usage",
                out(
                    "Plan: Free\nUsage: 0%\nNext reset: January 11, 01:51\nYou are logged in with cursor.com.\n",
                ),
            ),
            (
                "/bin/opencode auth list",
                out("Gemini API key  someone@example.com  stored\nGitHub Copilot  OAuth  stored\n"),
            ),
        ],
    );
    let got = by_runtime(d.detect());
    let status = |runtime, binary, path: &str, version: &str, login, detail: &str| RuntimeStatus {
        runtime,
        binary,
        found: true,
        path: Some(path.into()),
        version: Some(version.to_owned()),
        login,
        login_detail: Some(detail.to_owned()),
        problem: None,
    };
    assert_eq!(
        got[&Runtime::Claude],
        status(
            Runtime::Claude,
            "claude",
            "/bin/claude",
            "2.1.325",
            Login::LoggedIn,
            "claude.ai"
        )
    );
    assert_eq!(
        got[&Runtime::Codex],
        status(
            Runtime::Codex,
            "codex",
            "/bin/codex",
            "0.172.0",
            Login::LoggedIn,
            "Logged in using ChatGPT"
        )
    );
    assert_eq!(
        got[&Runtime::Agy],
        status(
            Runtime::Agy,
            "agy",
            "/bin/agy",
            "1.5.16",
            Login::Unknown,
            "agy has no login status command"
        )
    );
    assert_eq!(
        got[&Runtime::OpenCode],
        status(
            Runtime::OpenCode,
            "opencode",
            "/bin/opencode",
            "2.5.1",
            Login::LoggedIn,
            "2 providers"
        )
    );
    assert_eq!(
        got[&Runtime::Cursor],
        status(
            Runtime::Cursor,
            "cursor-agent",
            "/bin/cursor-agent",
            "2.0.15",
            Login::LoggedIn,
            "Free plan"
        )
    );
    assert!(got.values().all(RuntimeStatus::usable));
}

#[test]
fn detect_problems() {
    let d = fake(
        &[("claude", "/bin/claude"), ("codex", "/bin/codex")],
        &[
            ("/bin/claude --version", out("2.1.325 (Claude Code)\n")),
            (
                "/bin/claude auth status",
                Ok(CommandOutput {
                    stdout: br#"{"loggedIn": false}"#.to_vec(),
                    stderr: Vec::new(),
                    code: 1,
                }),
            ),
            (
                "/bin/codex --version",
                Ok(CommandOutput {
                    code: 127,
                    ..CommandOutput::default()
                }),
            ),
        ],
    );
    let got = by_runtime(d.detect());
    assert!(got[&Runtime::Claude].login == Login::LoggedOut && !got[&Runtime::Claude].usable());
    assert!(got[&Runtime::Codex].problem.is_some() && !got[&Runtime::Codex].usable());
    assert!(
        !got[&Runtime::Agy].found
            && got[&Runtime::Agy].problem.is_some()
            && !got[&Runtime::Agy].usable()
    );
}

/// #482, #479: a Cursor CLI build named by date and an OpenCode before 2.x are found
/// but not usable, and nothing past `--version` is run (the fake has no other answer).
#[test]
fn unmeasured_builds_are_not_supported() {
    let d = fake(
        &[
            ("cursor-agent", "/bin/cursor-agent"),
            ("opencode", "/bin/opencode"),
        ],
        &[
            ("/bin/cursor-agent --version", out("2026.12.10-bbb5732\n")),
            ("/bin/opencode --version", out("1.19.6\n")),
        ],
    );
    let got = by_runtime(d.detect());
    let cursor = &got[&Runtime::Cursor];
    assert_eq!(cursor.version.as_deref(), Some("2026.12.10-bbb5732"));
    assert!(
        cursor.found
            && !cursor.usable()
            && cursor
                .problem
                .as_deref()
                .is_some_and(|p| p.contains("not supported yet")),
        "{cursor:?}"
    );
    let opencode = &got[&Runtime::OpenCode];
    assert!(
        !opencode.usable()
            && opencode
                .problem
                .as_deref()
                .is_some_and(|p| p.contains("too old") && p.contains("2.x")),
        "{opencode:?}"
    );
}

/// #507: on Windows Cursor CLI installs only script shims, with its build in a
/// `versions` folder beside them; doctor names the build and why it is not supported,
/// and still starts nothing (the runner has no answers).
#[test]
fn cursor_shim_names_its_build() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("versions/2026.12.10-bbb5732")).unwrap();
    std::fs::write(dir.path().join("versions/promote-staged.cmd"), "").unwrap();
    let shim = dir.path().join("cursor-agent.cmd");
    let d = Detector::with_resolver(
        move |bin| match bin {
            "cursor-agent" => Err(ProgramProblem::ScriptShim { shim: shim.clone() }),
            _ => Err(ProgramProblem::NotFound),
        },
        Table(BTreeMap::new()),
        Duration::from_secs(1),
    );
    let got = by_runtime(d.detect());
    let cursor = &got[&Runtime::Cursor];
    assert_eq!(
        cursor.version.as_deref(),
        Some("2026.12.10-bbb5732"),
        "{cursor:?}"
    );
    assert!(
        cursor.found
            && !cursor.usable()
            && cursor
                .problem
                .as_deref()
                .is_some_and(|p| p.contains("not supported yet")),
        "{cursor:?}"
    );
}

/// #61: a CLI installed only as a script shim fails its check without being run, and
/// says which shim it found; a resolved native executable is the path reported.
#[test]
fn script_shim_fails_the_runtime_check() {
    let d = Detector::with_resolver(
        |bin| match bin {
            "codex" => Err(ProgramProblem::ScriptShim {
                shim: PathBuf::from("/npm/codex.cmd"),
            }),
            "claude" => Ok(PathBuf::from("/vendor/claude.exe")),
            _ => Err(ProgramProblem::NotFound),
        },
        Table(
            [
                (
                    "/vendor/claude.exe --version".to_owned(),
                    out("2.1.325 (Claude Code)\n"),
                ),
                (
                    "/vendor/claude.exe auth status".to_owned(),
                    out(r#"{"loggedIn": true}"#),
                ),
            ]
            .into(),
        ),
        Duration::from_secs(1),
    );
    let got = by_runtime(d.detect());
    let codex = &got[&Runtime::Codex];
    assert!(
        codex.found && !codex.usable() && codex.path.is_none(),
        "{codex:?}"
    );
    assert!(
        codex
            .problem
            .as_deref()
            .is_some_and(|p| p.contains("script shim") && p.contains("codex.cmd")),
        "{codex:?}"
    );
    let claude = &got[&Runtime::Claude];
    assert!(claude.usable(), "{claude:?}");
    assert_eq!(
        claude.path.as_deref(),
        Some(Path::new("/vendor/claude.exe"))
    );
    assert!(!got[&Runtime::Agy].found);
}

#[test]
fn claude_status_unexpected_output() {
    let d = fake(
        &[("claude", "/bin/claude")],
        &[
            ("/bin/claude --version", out("2.1.325 (Claude Code)")),
            ("/bin/claude auth status", out("not json")),
        ],
    );
    let s = &by_runtime(d.detect())[&Runtime::Claude];
    assert_eq!(s.login, Login::Unknown);
    assert!(
        s.login_detail
            .as_deref()
            .unwrap()
            .contains("unexpected output")
    );
    assert!(
        s.usable(),
        "an unknown login state must not make the runtime unusable"
    );
}

#[test]
fn command_failure_is_reported() {
    let d = fake(
        &[("claude", "/bin/claude")],
        &[("/bin/claude --version", Err("timed out".to_owned()))],
    );
    let s = &by_runtime(d.detect())[&Runtime::Claude];
    assert!(
        s.found && s.problem.as_deref().unwrap().contains("timed out"),
        "{s:?}"
    );
}

#[test]
fn system_runner() {
    let exe = std::env::current_exe().unwrap();
    // The test binary itself: `--list` prints the tests and exits 0.
    let res = SystemRunner
        .run(&exe, &["--list"], Duration::from_secs(30))
        .unwrap();
    assert_eq!(res.code, 0);
    let res = SystemRunner
        .run(&exe, &["--no-such-flag"], Duration::from_secs(30))
        .unwrap();
    assert_ne!(res.code, 0, "a non-zero exit is a result, not an error");
    assert!(
        SystemRunner
            .run(
                Path::new("/definitely/not/here"),
                &[],
                Duration::from_secs(1)
            )
            .is_err()
    );
}
