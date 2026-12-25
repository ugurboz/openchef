//! The policy enforced by the real kernel (S1, S2): a confined command cannot read a
//! secret in the home directory or write outside its writable paths, and can work in
//! its worktree.
#![cfg(any(target_os = "macos", target_os = "linux"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::path::{Path, PathBuf};
use std::process::Command;

use openchef_procs::{Spec, Stderr};
use openchef_sandbox::{Policy, check, wrap};

struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    ws: PathBuf,
    tmp: PathBuf,
    secret: PathBuf,
    state: PathBuf,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let home = root.join("home");
    let ws = home.join("ws");
    let tmp = home.join("tmp");
    let state = home.join(".openchef");
    for d in [&ws, &tmp, &state] {
        std::fs::create_dir_all(d).unwrap();
    }
    let secret = home.join("secret.txt");
    std::fs::write(&secret, "s3cret").unwrap();
    std::fs::write(state.join("state.db"), "db").unwrap();
    Fixture {
        _dir: dir,
        home,
        ws,
        tmp,
        secret,
        state,
    }
}

fn policy(f: &Fixture) -> Policy {
    Policy {
        home: f.home.clone(),
        writable: vec![f.ws.clone(), f.tmp.clone()],
        readable: Vec::new(),
        private: vec![f.state.clone()],
        protected: Vec::new(),
    }
}

/// Runs `sh -c script` confined; returns success and stderr.
fn confined(f: &Fixture, script: &str) -> (bool, String) {
    confined_with(f, &policy(f), script)
}

/// Runs `sh -c script` confined by `policy`; returns success and stderr.
fn confined_with(f: &Fixture, policy: &Policy, script: &str) -> (bool, String) {
    let spec = Spec {
        program: PathBuf::from("/bin/sh"),
        args: vec!["-c".into(), script.into()],
        dir: Some(f.ws.clone()),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        stderr: Stderr::Discard,
    };
    let helper = Path::new(env!("CARGO_BIN_EXE_sandbox-test-helper"));
    let w = wrap(policy, spec, helper).unwrap();
    let out = Command::new(&w.program)
        .args(&w.args)
        .current_dir(w.dir.as_ref().unwrap())
        .env_clear()
        .envs(w.env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn kernel_enforces_the_policy() {
    match check() {
        Ok(_) => {}
        // Only a Linux kernel without Landlock may skip (`openchef doctor` reports it in
        // the product); macOS always has Seatbelt.
        Err(e) if cfg!(target_os = "linux") => {
            eprintln!("skipped: {e}");
            return;
        }
        Err(e) => panic!("sandbox unavailable: {e}"),
    }
    let f = fixture();
    let secret = f.secret.display();
    let (ok, err) = confined(&f, &format!("cat '{secret}'"));
    assert!(!ok, "read a secret in the home directory: {err}");
    let (ok, _) = confined(&f, &format!("echo x > '{}/escape.txt'", f.home.display()));
    assert!(!ok, "wrote outside the worktree");
    assert!(!f.home.join("escape.txt").exists());
    let (ok, _) = confined(&f, &format!("cat '{}/state.db'", f.state.display()));
    assert!(!ok, "read OpenChef's private state");
    let (ok, err) = confined(
        &f,
        &format!(
            "echo x > out.txt && echo y > '{}/t' && cat /etc/hosts > /dev/null",
            f.tmp.display()
        ),
    );
    assert!(ok, "worktree, temp dir and system reads must work: {err}");
    assert!(f.ws.join("out.txt").exists());
}

/// An agent CLI's state home is writable, but the files in it that make the CLI run a
/// command are not: they can be read, not changed, replaced, removed or created.
#[test]
fn protected_paths_stay_read_only() {
    match check() {
        Ok(_) => {}
        // As in `kernel_enforces_the_policy`: only Linux without Landlock may skip.
        Err(e) if cfg!(target_os = "linux") => {
            eprintln!("skipped: {e}");
            return;
        }
        Err(e) => panic!("sandbox unavailable: {e}"),
    }
    let f = fixture();
    let cli = f.home.join(".claude");
    std::fs::create_dir_all(cli.join("projects")).unwrap();
    std::fs::write(cli.join("settings.json"), "{}").unwrap();
    let mut p = policy(&f);
    p.writable.push(cli.clone());
    p.protected = vec![cli.join("settings.json"), cli.join("hooks")];
    let c = cli.display();
    let (ok, err) = confined_with(
        &f,
        &p,
        &format!("echo x > '{c}/projects/t.jsonl' && cat '{c}/settings.json'"),
    );
    assert!(ok, "session state must stay writable: {err}");
    for denied in [
        format!("echo x > '{c}/settings.json'"),
        format!("rm '{c}/settings.json'"),
        format!("mv '{c}/settings.json' '{c}/projects/s'"),
        format!("mkdir '{c}/hooks'"),
    ] {
        let (ok, _) = confined_with(&f, &p, &denied);
        assert!(!ok, "allowed: {denied}");
    }
    assert_eq!(
        std::fs::read_to_string(cli.join("settings.json")).unwrap(),
        "{}"
    );
    assert!(!cli.join("hooks").exists());
}

/// Moving a folder that holds a protected file away, and putting another in its place,
/// would replace the file without writing it; a hard link would write it by another name.
#[test]
fn protected_paths_cannot_be_swapped() {
    match check() {
        Ok(_) => {}
        // As in `kernel_enforces_the_policy`: only Linux without Landlock may skip.
        Err(e) if cfg!(target_os = "linux") => {
            eprintln!("skipped: {e}");
            return;
        }
        Err(e) => panic!("sandbox unavailable: {e}"),
    }
    let f = fixture();
    let state = f.home.join(".gemini");
    let cli = state.join("cli");
    std::fs::create_dir_all(cli.join("log")).unwrap();
    std::fs::write(cli.join("settings.json"), "{}").unwrap();
    let mut p = policy(&f);
    p.writable.push(state.clone());
    p.protected = vec![
        cli.join("settings.json"),
        cli.join("own").join("settings.json"),
    ];
    let (s, c, ws) = (state.display(), cli.display(), f.ws.display());
    let (ok, err) = confined_with(&f, &p, &format!("echo x > '{c}/log/t'"));
    assert!(ok, "session state must stay writable: {err}");
    for denied in [
        format!("mv '{c}' '{s}/gone'"),
        format!("mv '{c}' '{ws}/gone'"),
        format!("mv '{s}' '{ws}/gone'"),
        format!("ln -s '{ws}' '{c}/own'"),
        format!("mkdir '{c}/own'"),
        format!("ln '{c}/settings.json' '{ws}/s' && echo x > '{ws}/s'"),
    ] {
        let (ok, _) = confined_with(&f, &p, &denied);
        assert!(!ok, "allowed: {denied}");
    }
    let kept = std::fs::read_to_string(cli.join("settings.json")).unwrap();
    assert_eq!(kept, "{}");
}

/// A confined agent runs as the same user as OpenChef, whose environment holds the
/// user's keys: the kernel must not show it (Landlock's rule about other processes).
#[cfg(target_os = "linux")]
#[test]
fn other_processes_environments_are_closed() {
    if let Err(e) = check() {
        eprintln!("skipped: {e}");
        return;
    }
    let f = fixture();
    let me = std::process::id();
    let (ok, err) = confined(&f, "cat /proc/self/environ > /dev/null");
    assert!(ok, "its own must stay readable: {err}");
    for file in ["environ", "mem", "maps"] {
        let (ok, _) = confined(&f, &format!("head -c 1 /proc/{me}/{file}"));
        assert!(!ok, "read the {file} of the process outside");
    }
}
