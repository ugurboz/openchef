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
    CommandOutput, Detector, Login, PlanTier, Runner, Runtime, RuntimeStatus, SystemRunner,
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

/// Answers a version check only once every CLI's has started.
#[derive(Default)]
struct Together(std::sync::Mutex<usize>, std::sync::Condvar);

impl Runner for Together {
    fn run(&self, _: &Path, args: &[&str], _: Duration) -> Result<CommandOutput, String> {
        if args != ["--version"] {
            return Ok(CommandOutput::default());
        }
        let mut started = self.0.lock().unwrap();
        *started += 1;
        self.1.notify_all();
        let (_started, late) = self
            .1
            .wait_timeout_while(started, Duration::from_secs(10), |n| {
                *n < Runtime::NATIVE.len()
            })
            .unwrap();
        if late.timed_out() {
            return Err("ran alone".into());
        }
        Ok(CommandOutput::default())
    }
}

/// `init` took 17 s on a computer with slow CLIs (#238): they are checked at once, and
/// answered in their usual order.
#[test]
fn every_cli_is_checked_at_the_same_time() {
    let d = Detector::new(
        |bin| Some(PathBuf::from(bin)),
        Together::default(),
        Duration::from_secs(1),
    );
    let got = d.detect();
    let order: Vec<Runtime> = got.iter().map(|s| s.runtime).collect();
    assert_eq!(order, Runtime::NATIVE);
    for s in got {
        assert!(!s.problem.unwrap_or_default().contains("ran alone"));
    }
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
    let status = |runtime, binary: &'static str, path: &str, version: &str, login, detail: &str| {
        RuntimeStatus {
            runtime,
            binary: std::borrow::Cow::Borrowed(binary),
            found: true,
            path: Some(path.into()),
            version: Some(version.to_owned()),
            login,
            login_detail: Some(detail.to_owned()),
            problem: None,
            confined_only: false,
        }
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

/// D-107, #479: a date build that does not lie beside Cursor CLI's files, and an OpenCode
/// before 2.x, are found but not usable, and nothing past `--version` is run (the fake has
/// no other answer).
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
    for (runtime, version, why) in [
        (Runtime::Cursor, "2026.12.10-bbb5732", "no index.js"),
        (Runtime::OpenCode, "1.19.6", "too old"),
    ] {
        let st = &got[&runtime];
        assert_eq!(st.version.as_deref(), Some(version));
        assert!(
            st.found && !st.usable() && st.problem.as_deref().is_some_and(|p| p.contains(why)),
            "{st:?}"
        );
    }
}

/// Doctor over the Cursor CLI `program` starts (with `script`), signed in or not.
fn cursor_cli(
    resolved: Result<PathBuf, ProgramProblem>,
    command: &str,
    status: &str,
) -> RuntimeStatus {
    let answers = [
        ("--version", "2026.12.10-bbb5732\n"),
        ("status", status),
        (
            "about",
            "About Cursor CLI\n\nCLI Version         2026.12.10-bbb5732\nSubscription Tier   Free\nUser Email          someone@example.com\n",
        ),
    ];
    let d = Detector::with_resolver(
        move |bin| match bin {
            "cursor-agent" => resolved.clone(),
            _ => Err(ProgramProblem::NotFound),
        },
        Table(
            answers
                .iter()
                .map(|(args, text)| (format!("{command} {args}"), out(text)))
                .collect(),
        ),
        Duration::from_secs(1),
    );
    by_runtime(d.detect()).remove(&Runtime::Cursor).unwrap()
}

/// D-107: Cursor CLI is usable, only confined; its login and plan come from `status` and
/// `about` (never `usage`: the fake has no answer), without the account's address.
#[test]
fn cursor_cli_is_usable_only_confined() {
    let dir = tempfile::tempdir().unwrap();
    let launcher = dir.path().join("cursor-agent");
    for f in [&launcher, &dir.path().join("index.js")] {
        std::fs::write(f, "").unwrap();
    }
    let run = launcher.display().to_string();
    let st = cursor_cli(
        Ok(launcher.clone()),
        &run,
        " \u{2713} Logged in as someone@example.com\n",
    );
    assert_eq!(st.version.as_deref(), Some("2026.12.10-bbb5732"));
    assert!(st.usable() && st.confined_only, "{st:?}");
    assert_eq!(
        (st.login, st.login_detail.as_deref()),
        (Login::LoggedIn, Some("Free plan"))
    );
    // #575: init writes the plan the CLI named, and none for a signed-out CLI.
    assert_eq!(st.plan_tier(), Some(PlanTier::Free));
    let out = cursor_cli(Ok(launcher), &run, "Not logged in\n");
    assert_eq!(out.login, Login::LoggedOut, "{out:?}");
    assert_eq!(out.plan_tier(), None);
}

/// #507, #482: on Windows Cursor CLI installs only script shims; doctor runs the build
/// behind them with its own Node.
#[cfg(windows)]
#[test]
fn cursor_shim_runs_its_build() {
    let dir = tempfile::tempdir().unwrap();
    let build = dir.path().join("versions").join("2026.12.10-bbb5732");
    std::fs::create_dir_all(&build).unwrap();
    let (node, script) = (build.join("node.exe"), build.join("index.js"));
    let shim = dir.path().join("cursor-agent.cmd");
    for f in [&node, &script, &shim] {
        std::fs::write(f, "").unwrap();
    }
    let st = cursor_cli(
        Err(ProgramProblem::ScriptShim { shim }),
        &format!("{} {}", node.display(), script.display()),
        "Logged in\n",
    );
    assert!(st.usable() && st.confined_only, "{st:?}");
    assert_eq!(st.path, Some(node));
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

/// #646: a command that leaves a child holding its stdout open still answers soon
/// after it exits, with what it printed.
#[cfg(unix)]
#[test]
fn a_child_left_holding_the_pipe_does_not_hold_the_runner() {
    let started = std::time::Instant::now();
    let res = SystemRunner
        .run(
            Path::new("/bin/sh"),
            &["-c", "echo listed; sleep 20 &"],
            Duration::from_secs(30),
        )
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(String::from_utf8_lossy(&res.stdout).trim(), "listed");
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
