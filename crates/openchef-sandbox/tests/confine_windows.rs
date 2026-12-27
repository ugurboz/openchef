//! The policy enforced by Windows itself (S3 Part D): a command confined in the
//! `AppContainer` cannot read a secret in the home directory or OpenChef's state, cannot
//! write outside its writable paths, and neither can a process it starts; it can work
//! in its worktree and temp dir and read system files. `release` removes every ACE the
//! sandbox added.
//!
//! The scripts run through `cmd /d /s /c`. The unconfined controls pass them with the C
//! runtime's `\"` escaping, which `cmd.exe` does not undo, so these scripts name paths
//! through environment variables and never quote them; every denial has a control that
//! shows the same script works where it is allowed.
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
        protected: Vec::new(),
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
    confined_policy(f, &policy(f), script, input)
}

fn confined_policy(f: &Fixture, policy: &Policy, script: &str, input: &str) -> Output {
    let spec = cmd_spec(f, script);
    let json = serde_json::to_string(policy).unwrap();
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

/// A verification command arrives as `cmd /d /s /c "<command>"`, already quoted for
/// `cmd.exe`, and reaches it as written: the same command line as without the sandbox.
#[test]
fn quotes_reach_a_confined_cmd_unchanged() {
    let f = fixture();
    let out = confined(&f, r#""echo one && echo "x y"""#);
    succeeds(&out, "a quoted command");
    let lines: Vec<String> = text(&out.stdout)
        .lines()
        .map(|l| l.trim_end().to_owned())
        .collect();
    assert_eq!(lines, ["one", r#""x y""#]);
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

/// Whether `check` refuses this machine because its null device is closed to
/// `AppContainer`s, as on the Windows Server images.
fn null_device_closed() -> bool {
    check().is_err_and(|e| e.to_string().contains("null device"))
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
    let nul = confined(&f, "echo x> nul");
    if null_device_closed() {
        // Windows Server: `check` and `wrap` refuse this machine for it (D-051).
        assert!(!nul.status.success(), "the null device opened");
    } else {
        succeeds(&nul, "a write to the null device");
    }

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

/// The ACL of `path` names a capability, which only the sandbox's ACEs do.
fn opened(path: &Path) -> bool {
    let out = Command::new(system32().join("icacls.exe"))
        .arg(path)
        .output()
        .unwrap();
    assert!(out.status.success(), "icacls: {}", text(&out.stderr));
    text(&out.stdout).contains("S-1-15-3-1024-")
}

/// #717: a preparation killed in the middle of its walk leaves the root without its ACE,
/// so the next one walks again and a confined command reads the last file.
#[test]
fn a_preparation_cut_off_is_done_again() {
    let f = fixture();
    for d in 0..50 {
        let sub = f.ws.join(format!("d{d:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for n in 0..100 {
            std::fs::write(sub.join(format!("f{n:02}.txt")), "deep").unwrap();
        }
    }
    let first = f.ws.join("d00").join("f00.txt");
    let last = f.ws.join("d49").join("f99.txt");
    let json = serde_json::to_string(&policy(&f)).unwrap();
    let prepare = || {
        Command::new(HELPER)
            .args([HELPER_COMMAND, "--prepare", &json])
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let mut cut = prepare();
    while !opened(&first) {
        assert!(cut.try_wait().unwrap().is_none(), "ended before its walk");
    }
    cut.kill().unwrap();
    cut.wait().unwrap();
    assert!(!opened(&f.ws), "the root has its ACE before the walk ended");

    let out = prepare().wait_with_output().unwrap();
    succeeds(&out, "the second preparation");
    assert!(opened(&f.ws) && opened(&last));
    let out = confined(&f, r"type d49\f99.txt");
    succeeds(&out, "reading the last file");
    assert_eq!(text(&out.stdout), "deep");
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

/// The 8.3 form of `path`, or `None` when the volume keeps no short names.
#[allow(unsafe_code)] // One Win32 call; this crate is allowed `unsafe` (AGENTS.md §3).
fn short_name(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: `wide` is NUL-terminated; `buf` holds `buf.len()` UTF-16 units.
    let n = unsafe {
        GetShortPathNameW(
            wide.as_ptr(),
            buf.as_mut_ptr(),
            u32::try_from(buf.len()).unwrap(),
        )
    };
    let n = usize::try_from(n).unwrap();
    if n == 0 || n >= buf.len() {
        return None;
    }
    let short = PathBuf::from(OsString::from_wide(&buf[..n]));
    (short != path).then_some(short)
}

/// A work directory given by its short name (the CI runner's temp dir is
/// `C:\Users\RUNNER~1\…`) still lets the command redirect to `nul` and start children:
/// the helper starts it in the long form, which it can use without listing the
/// closed directories above the worktree.
#[test]
fn a_short_work_dir_is_lengthened() {
    let f = fixture();
    let long = f.ws.join("a-long-directory-name");
    std::fs::create_dir_all(&long).unwrap();
    let Some(short) = short_name(&long) else {
        eprintln!("this volume keeps no short names: nothing to test");
        return;
    };
    let json = serde_json::to_string(&policy(&f)).unwrap();
    let out = Command::new(HELPER)
        .args([HELPER_COMMAND, "--policy", &json, "--"])
        .arg(cmd_exe())
        .args(["/d", "/s", "/c", "cd & type nul & %SBX_CMD% /d /c exit 0"])
        .current_dir(&short)
        .env_clear()
        .envs(env(&f))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    succeeds(&out, &format!("a run in {}", short.display()));
    assert!(
        text(&out.stdout).contains("a-long-directory-name"),
        "the command runs in the long form: {}",
        text(&out.stdout)
    );
    release(&policy(&f)).unwrap();
}

/// #290: an agent CLI's state home is writable, but the files in it that make the CLI
/// run a command are not: they can be read, not changed, replaced, removed or created.
#[test]
fn protected_paths_stay_read_only() {
    let f = fixture();
    let cli = f.home.join(".claude");
    std::fs::create_dir_all(cli.join("projects")).unwrap();
    std::fs::write(cli.join("settings.json"), "{}").unwrap();
    let mut p = policy(&f);
    p.writable.push(cli.clone());
    p.protected = vec![cli.join("settings.json"), cli.join("hooks")];
    let c = cli.display();
    let out = confined_policy(
        &f,
        &p,
        &format!(r"echo x> {c}\projects\t.jsonl && type {c}\settings.json"),
        "",
    );
    succeeds(&out, "session state must stay writable");
    for denied in [
        format!(r"echo x> {c}\settings.json"),
        // `del` reports a denied file but exits 0: the file decides.
        format!(r"del /q {c}\settings.json & if exist {c}\settings.json (exit 1) else (exit 0)"),
        format!(r"ren {c}\settings.json s.json"),
        format!(r"move {c}\settings.json {c}\projects\s.json"),
        format!(r"mkdir {c}\hooks"),
        format!(r"echo x> {c}\new.json"),
    ] {
        let out = confined_policy(&f, &p, &denied, "");
        assert!(
            !out.status.success(),
            "allowed: {denied}\n{}",
            text(&out.stdout)
        );
    }
    assert_eq!(
        std::fs::read_to_string(cli.join("settings.json")).unwrap(),
        "{}"
    );
    assert!(!cli.join("hooks").exists());
    assert!(!cli.join("new.json").exists());
    release(&p).unwrap();
}

/// The capability SID (`S-1-15-3-1024-…`) Windows derives from `name`, as icacls shows it.
#[allow(unsafe_code)] // Two Win32 calls; this crate is allowed `unsafe` (AGENTS.md §3).
fn capability_sid(name: &str) -> String {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{DeriveCapabilitySidsFromName, PSID};
    let wide: Vec<u16> = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain([0])
        .collect();
    let mut groups: *mut PSID = std::ptr::null_mut();
    let mut caps: *mut PSID = std::ptr::null_mut();
    let (mut n_groups, mut n_caps) = (0u32, 0u32);
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and every out pointer is valid; `caps` holds
    // `n_caps` SIDs and `text` a NUL-terminated string when the calls succeed. The test
    // leaks what Windows allocated.
    unsafe {
        let derived = DeriveCapabilitySidsFromName(
            wide.as_ptr(),
            &raw mut groups,
            &raw mut n_groups,
            &raw mut caps,
            &raw mut n_caps,
        );
        assert!(derived != 0 && n_caps > 0, "{name}");
        assert!(ConvertSidToStringSidW(*caps, &raw mut text) != 0);
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

/// `path` as the helper names it: canonical, lowercase.
fn canonical_name(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .to_lowercase()
}

/// D-107: a confined program may resolve the directories above its paths, which opens
/// each one as Node's native `realpath` does; a directory beside them stays closed.
#[test]
fn directories_above_the_worktree_resolve() {
    let f = fixture();
    std::fs::copy(HELPER, f.tools.join("resolve.exe")).unwrap();
    let beside = f.home.join("beside");
    std::fs::create_dir(&beside).unwrap();
    let home = confined(&f, r"%SBX_TOOLS%\resolve.exe realpath %SBX_HOME%");
    // The Windows Server images open the directory but refuse an AppContainer its full
    // name; `check` refuses those machines anyway (D-051).
    let only_unnamed = |o: &Output| text(&o.stderr).starts_with("name: ");
    if !(null_device_closed() && only_unnamed(&home)) {
        succeeds(&home, "resolving the home");
    }
    let script = r"%SBX_TOOLS%\resolve.exe realpath %SBX_HOME%\beside";
    read_denied(&f, script);
    assert!(!only_unnamed(&confined(&f, script)), "beside opened");
    read_denied(&f, "dir %SBX_HOME%");
    release(&policy(&f)).unwrap();
}

/// PowerShell starts in the worktree, not in `C:\` (#406): it reads the attributes of
/// every directory above it, which the sandbox opens with one non-inherited ACE per
/// directory (D-087), without the names in them. `release` removes those ACEs.
#[test]
fn powershell_starts_in_the_worktree() {
    let f = fixture();
    let ps = r"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile -NonInteractive -Command";
    // Engine variables, not cmdlets: the Windows Server runner's AppContainer cannot load
    // PowerShell's modules, so `Get-Location` itself is missing there.
    let out = confined(&f, &format!("{ps} $PWD.Path"));
    succeeds(&out, "PowerShell");
    let ws = canonical_name(&f.ws);
    assert_eq!(
        text(&out.stdout).trim().to_lowercase(),
        ws.strip_prefix(r"\\?\").unwrap_or(&ws),
        "PowerShell's location\nstderr: {}",
        text(&out.stderr)
    );
    read_denied(
        &f,
        &format!(
            "{ps} [IO.Directory]::GetFileSystemEntries([IO.Path]::GetDirectoryName($PWD.Path))"
        ),
    );

    // Directories above the worktree the user owns get exactly one ACE each, for the
    // home's capability, shared by the worktree and the temp dir; nothing inherits it.
    let profile = std::env::home_dir().unwrap().canonicalize().unwrap();
    let home = canonical_name(&f.home);
    let owned: Vec<PathBuf> =
        f.ws.canonicalize()
            .unwrap()
            .ancestors()
            .skip(1)
            .take_while(|a| a.starts_with(&profile))
            .map(Path::to_path_buf)
            .collect();
    assert!(owned.len() >= 3, "{owned:?}");
    let ours = |a: &Path| -> Vec<String> {
        let sid = capability_sid(&format!(
            "openchef.sandbox.attributes:{home}|{}",
            a.to_string_lossy().to_lowercase()
        ));
        capability_aces(a)
            .into_iter()
            .filter(|l| l.contains(&sid))
            .collect()
    };
    for a in &owned {
        let aces = ours(a);
        assert_eq!(aces.len(), 1, "{}: {aces:?}", a.display());
        assert!(
            aces[0].ends_with(":(S,RA)"),
            "attributes only, not inherited: {aces:?}"
        );
    }
    assert_eq!(
        capability_aces(&f.home).len(),
        1,
        "one ACE on the shared home"
    );
    assert_eq!(
        capability_aces(&f.ws.join("readme.txt")).len(),
        1,
        "the worktree's file inherits the worktree's ACE alone"
    );

    release(&policy(&f)).unwrap();
    for a in &owned {
        assert_eq!(ours(a), Vec::<String>::new(), "release: {}", a.display());
    }
}
