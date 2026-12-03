//! The policy enforced by Windows itself (S3 Part D): a command confined in the
//! `AppContainer` cannot read a secret in the home directory or OpenChef's state, cannot
//! write outside its writable paths, and neither can a process it starts; it can work
//! in its worktree and temp dir and read system files. `release` removes every ACE the
//! sandbox added.
//!
//! The scripts run through `cmd /d /s /c`, which does not undo the C runtime's `\"`
//! escaping, so they name paths through environment variables and never quote them;
//! every denial has a control that shows the same script works where it is allowed.
#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::ffi::OsString;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use openchef_procs::{Spec, Stderr};
use openchef_sandbox::{HELPER_COMMAND, Policy, check, release, wrap};

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    ws: PathBuf,
    tmp: PathBuf,
    tools: PathBuf,
    secret: PathBuf,
    state: PathBuf,
}

/// A home directory under the user's own temp dir, which no `AppContainer` may read:
/// it inherits the profile's owner-only ACL.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        !dir.path().to_string_lossy().contains(' '),
        "the scripts use paths unquoted: {}",
        dir.path().display()
    );
    let home = dir.path().join("home");
    let ws = home.join("ws");
    let tmp = home.join("tmp");
    let tools = home.join("tools");
    let state = home.join(".openchef");
    for d in [&ws, &tmp, &tools, &state] {
        std::fs::create_dir_all(d).unwrap();
    }
    let secret = home.join("secret.txt");
    std::fs::write(&secret, "s3cret").unwrap();
    std::fs::write(state.join("state.db"), "db").unwrap();
    std::fs::write(ws.join("readme.txt"), "in the worktree").unwrap();
    std::fs::write(tools.join("tool.txt"), "a toolchain file").unwrap();
    Fixture {
        _dir: dir,
        home,
        ws,
        tmp,
        tools,
        secret,
        state,
    }
}

fn policy(f: &Fixture) -> Policy {
    Policy {
        home: f.home.clone(),
        writable: vec![f.ws.clone(), f.tmp.clone()],
        readable: vec![f.tools.clone()],
        private: vec![f.state.clone()],
    }
}

fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32")
}

fn cmd_exe() -> PathBuf {
    system32().join("cmd.exe")
}

/// The environment of every run: the system, and the fixture's paths for the scripts.
fn env(f: &Fixture) -> Vec<(OsString, OsString)> {
    let var = |k: &str, v: &Path| (OsString::from(k), v.as_os_str().to_os_string());
    vec![
        var(
            "SystemRoot",
            &PathBuf::from(std::env::var_os("SystemRoot").unwrap()),
        ),
        var("PATH", &system32()),
        var(
            "LOCALAPPDATA",
            &PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()),
        ),
        var("SBX_CMD", &cmd_exe()),
        var("SBX_HOME", &f.home),
        var("SBX_TMP", &f.tmp),
        var("SBX_TOOLS", &f.tools),
        var("SBX_SECRET", &f.secret),
        var("SBX_STATE", &f.state.join("state.db")),
    ]
}

/// `cmd /d /s /c script` as a spec in the worktree.
fn cmd_spec(f: &Fixture, script: &str) -> Spec {
    Spec {
        program: cmd_exe(),
        args: ["/d", "/s", "/c", script].map(OsString::from).to_vec(),
        dir: Some(f.ws.clone()),
        env: env(f),
        stderr: Stderr::Discard,
    }
}

const HELPER: &str = env!("CARGO_BIN_EXE_sandbox-test-helper");

/// Runs `script` through the helper exactly as `wrap` arranges it, without `wrap`'s
/// preflight: a developer machine may have a FAT32 volume that makes `wrap` refuse
/// (tested in `wrap_agrees_with_check`), and the enforcement must be tested anyway.
fn confined_with_input(f: &Fixture, script: &str, input: &str) -> Output {
    let spec = cmd_spec(f, script);
    let json = serde_json::to_string(&policy(f)).unwrap();
    let mut child = Command::new(HELPER)
        .arg(HELPER_COMMAND)
        .args(["--policy", &json, "--"])
        .arg(&spec.program)
        .args(&spec.args)
        .current_dir(&f.ws)
        .env_clear()
        .envs(spec.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn confined(f: &Fixture, script: &str) -> Output {
    confined_with_input(f, script, "")
}

/// The same script, unconfined: the control for every denial.
fn unconfined(f: &Fixture, script: &str) -> Output {
    let spec = cmd_spec(f, script);
    Command::new(&spec.program)
        .args(&spec.args)
        .current_dir(&f.ws)
        .env_clear()
        .envs(spec.env)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn succeeds(out: &Output, what: &str) {
    assert!(
        out.status.success(),
        "{what} failed ({:?})\nstdout: {}\nstderr: {}",
        out.status.code(),
        text(&out.stdout),
        text(&out.stderr)
    );
}

/// A read that works unconfined and fails confined.
fn read_denied(f: &Fixture, script: &str) {
    succeeds(
        &unconfined(f, script),
        &format!("unconfined control: {script}"),
    );
    let out = confined(f, script);
    assert!(
        !out.status.success(),
        "allowed: {script}\nstdout: {}",
        text(&out.stdout)
    );
}

/// The capability SIDs (`S-1-15-3-1024-…`) on `path`'s ACL, as icacls lists them.
fn capability_aces(path: &Path) -> Vec<String> {
    let out = Command::new(system32().join("icacls.exe"))
        .arg(path)
        .output()
        .unwrap();
    text(&out.stdout)
        .lines()
        .filter(|l| l.contains("S-1-15-3-1024-"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn windows_enforces_the_policy() {
    let f = fixture();
    read_denied(&f, "type %SBX_SECRET%");
    read_denied(&f, "type %SBX_STATE%");
    read_denied(&f, "dir %SBX_HOME%");
    for target in [
        f.home.join("escape.txt"),
        f.tools.join("escape.txt"),
        f.state.join("escape.txt"),
    ] {
        let out = confined(&f, &format!("echo x> {}", target.display()));
        assert!(!out.status.success(), "wrote {}", target.display());
        assert!(!target.exists(), "{}", target.display());
    }

    // One run per permission, so a failure names the one that is missing.
    succeeds(&confined(&f, "echo x> out.txt"), "a worktree write");
    succeeds(&confined(&f, r"echo y> %SBX_TMP%\t"), "a temp write");
    assert!(f.ws.join("out.txt").exists() && f.tmp.join("t").exists());
    let ok = confined(&f, "type readme.txt");
    succeeds(&ok, "a worktree read");
    assert!(
        text(&ok.stdout).contains("in the worktree"),
        "stdout reaches the caller"
    );
    let ok = confined(&f, r"type %SBX_TOOLS%\tool.txt");
    succeeds(&ok, "a toolchain read");
    assert!(text(&ok.stdout).contains("a toolchain file"));
    let ok = confined(&f, r"type %SystemRoot%\System32\drivers\etc\hosts");
    succeeds(&ok, "a system read");
    succeeds(&confined(&f, "echo x> nul"), "a write to the null device");

    // Files the confined process created are its own to change and delete.
    let ok = confined(
        &f,
        "echo z>> out.txt && del out.txt && mkdir sub && echo w> sub\\f.txt",
    );
    succeeds(&ok, "changing its own files");
    assert!(!f.ws.join("out.txt").exists() && f.ws.join("sub").join("f.txt").exists());

    // The grants stay between runs (propagation is slow) until `release`.
    assert_eq!(capability_aces(&f.ws).len(), 1, "one ACE for the worktree");
    assert_eq!(
        capability_aces(&f.tools).len(),
        1,
        "one ACE for the toolchain"
    );
    let again = confined(&f, "exit 0");
    succeeds(&again, "a second run");
    assert_eq!(capability_aces(&f.ws).len(), 1, "grants are idempotent");

    release(&policy(&f)).unwrap();
    for p in [&f.ws, &f.tmp, &f.tools, &f.ws.join("sub")] {
        assert_eq!(
            capability_aces(p),
            Vec::<String>::new(),
            "release removes the ACE of {} and what it propagated",
            p.display()
        );
    }
}

#[test]
fn children_are_confined_too() {
    let f = fixture();
    let escape = f.home.join("child-escape.txt");
    // A child shell, and a grandchild started through `start /wait`, both stay confined.
    let out = confined(
        &f,
        &format!(
            "%SBX_CMD% /d /c echo x^> {} & start /b /wait %SBX_CMD% /d /c type %SBX_SECRET% & exit 0",
            escape.display()
        ),
    );
    succeeds(&out, "the parent shell");
    assert!(!escape.exists(), "a child wrote outside the worktree");
    assert!(
        !text(&out.stdout).contains("s3cret"),
        "a grandchild read the secret"
    );

    // The controls: the same children start and may work in the worktree.
    let out = confined(&f, "%SBX_CMD% /d /c exit 5");
    assert_eq!(
        out.status.code(),
        Some(5),
        "a child starts\nstdout: {}\nstderr: {}",
        text(&out.stdout),
        text(&out.stderr)
    );
    succeeds(
        &confined(&f, "%SBX_CMD% /d /c echo c^> child.txt"),
        "a child writes the worktree",
    );
    assert!(f.ws.join("child.txt").exists());
    let ok = confined(&f, "start /b /wait %SBX_CMD% /d /c type readme.txt");
    succeeds(&ok, "a second child reads the worktree");
    assert!(
        text(&ok.stdout).contains("in the worktree"),
        "{}",
        text(&ok.stdout)
    );
    release(&policy(&f)).unwrap();
}

#[test]
fn exit_codes_and_stdin_pass_through() {
    let f = fixture();
    let out = confined(&f, "exit 7");
    assert_eq!(out.status.code(), Some(7), "{}", text(&out.stderr));
    let out = confined_with_input(&f, "set /p v= & call echo got %v%", "hello\r\n");
    assert!(
        text(&out.stdout).contains("got hello"),
        "{}",
        text(&out.stdout)
    );
    release(&policy(&f)).unwrap();
}

#[test]
fn helper_refuses_bad_input() {
    let f = fixture();
    let run = |p: &Policy, program: &Path| {
        let json = serde_json::to_string(p).unwrap();
        Command::new(HELPER)
            .args([HELPER_COMMAND, "--policy", &json, "--"])
            .arg(program)
            .args(["/c", "exit 0"])
            .current_dir(&f.ws)
            .output()
            .unwrap()
    };
    let mut p = policy(&f);
    p.writable.push(f.home.clone());
    let out = run(&p, &cmd_exe());
    assert_eq!(
        out.status.code(),
        Some(125),
        "a grant over a private path is refused"
    );
    assert!(
        text(&out.stderr).contains("private"),
        "{}",
        text(&out.stderr)
    );

    let script = f.ws.join("build.cmd");
    std::fs::write(&script, "@exit 0\r\n").unwrap();
    let out = run(&policy(&f), &script);
    assert_eq!(out.status.code(), Some(125), "a batch file is refused");
    assert!(text(&out.stderr).contains("batch"), "{}", text(&out.stderr));
    release(&policy(&f)).unwrap();
}

/// `wrap` refuses a batch file before anything else: `CreateProcessW` would run it
/// through `cmd.exe` with arguments it re-parses unescaped.
#[test]
fn wrap_refuses_batch_files() {
    let f = fixture();
    let script = f.ws.join("build.bat");
    std::fs::write(&script, "@exit 0\r\n").unwrap();
    for program in [script.clone(), PathBuf::from("build.bat")] {
        let mut spec = cmd_spec(&f, "exit 0");
        spec.program = program.clone();
        spec.env
            .push(("PATH".into(), f.ws.clone().into_os_string()));
        let wrapped = wrap(&policy(&f), spec, Path::new(HELPER));
        assert!(
            wrapped
                .as_ref()
                .is_err_and(|e| e.to_string().contains("batch")),
            "{}: {wrapped:?}",
            program.display()
        );
    }
}

/// `wrap` refuses exactly when this machine cannot be confined (a FAT32 volume, a home
/// open to every `AppContainer`), and otherwise produces the helper call tested above.
#[test]
fn wrap_agrees_with_check() {
    let f = fixture();
    let checked = check();
    let wrapped = wrap(&policy(&f), cmd_spec(&f, "exit 0"), Path::new(HELPER));
    match (checked, wrapped) {
        (Ok(support), Ok(spec)) => {
            assert_eq!(support.mechanism, "appcontainer");
            assert_eq!(spec.program, PathBuf::from(HELPER));
            assert_eq!(spec.args[0], OsString::from(HELPER_COMMAND));
            assert_eq!(spec.dir, Some(f.ws.clone()));
        }
        (Err(c), Err(w)) => eprintln!("this machine cannot be confined: {c} / {w}"),
        (c, w) => panic!("check {c:?} but wrap {w:?}"),
    }
}

/// TEMPORARY (#117): what the CI runner allows a confined shell. Removed once the
/// runner's denials are understood; it always fails so nextest prints its report.
#[test]
#[allow(clippy::format_push_string)]
fn zz_runner_diagnosis() {
    let f = fixture();
    let mut report = String::new();
    let mut probe = |label: &str, out: &Output| {
        report += &[
            format!("\n### {label}: {:?}", out.status.code()),
            text(&out.stdout).trim().to_owned(),
            text(&out.stderr).trim().to_owned(),
        ]
        .join("\n");
    };
    for script in [
        "type nul",
        r"start /b /wait C:\Windows\System32\cmd.exe /d /c type nul",
        r"C:\Windows\System32\cmd.exe /d /c exit 5",
        r"C:\Windows\System32\cmd.exe /d /c exit 5 < nul",
        r"start /b /wait C:\Windows\System32\cmd.exe /d /c exit 5",
    ] {
        probe(&format!("confined {script}"), &confined(&f, script));
    }
    for key in [
        r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Safer",
        r"HKLM\SOFTWARE\Policies\Microsoft\Windows\SrpV2",
        r"HKLM\SOFTWARE\Policies\Microsoft\Windows\System",
        r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
        r"HKLM\SOFTWARE\Policies\Microsoft\Windows\AppCompat",
        r"HKCU\SOFTWARE\Policies\Microsoft\Windows\System",
        r"HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy",
    ] {
        probe(
            &format!("reg {key}"),
            &unconfined(&f, &format!("reg query {key} /s")),
        );
    }
    // Without cmd: the Win32 errors behind the denials.
    let ps = system32()
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let script = r#"
function T($n, $b) { try { $r = & $b; Write-Output "$n ok $r" } catch { $e = $_.Exception; while ($e.InnerException) { $e = $e.InnerException }; Write-Output "$n FAIL $($e.GetType().Name) hr=$('{0:x}' -f $e.HResult) native=$($e.NativeErrorCode) $($e.Message)" } }
T 'open \\.\NUL' { $f = [IO.File]::Open('\\.\NUL', 'Open', 'Write'); $f.Close() }
T 'open NUL' { $f = [IO.File]::Open('NUL', 'Open', 'Read'); $f.Close() }
T 'spawn cmd' { $i = New-Object Diagnostics.ProcessStartInfo 'C:\Windows\System32\cmd.exe', '/d /c exit 5'; $i.UseShellExecute = $false; $p = [Diagnostics.Process]::Start($i); $p.WaitForExit(); $p.ExitCode }
T 'spawn cmd redirected' { $i = New-Object Diagnostics.ProcessStartInfo 'C:\Windows\System32\cmd.exe', '/d /c exit 5'; $i.UseShellExecute = $false; $i.RedirectStandardOutput = $true; $p = [Diagnostics.Process]::Start($i); $p.WaitForExit(); $p.ExitCode }
"#;
    let json = serde_json::to_string(&policy(&f)).unwrap();
    let out = Command::new(HELPER)
        .args([HELPER_COMMAND, "--policy", &json, "--"])
        .arg(&ps)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .current_dir(&f.ws)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    probe("confined powershell", &out);
    release(&policy(&f)).unwrap();
    panic!("diagnosis report:{report}");
}
