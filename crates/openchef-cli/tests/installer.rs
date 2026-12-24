//! The part of the Windows installer that is ours (`scripts/replace_running.ps1`, put into
//! dist's script at release): it updates an OpenChef that is running (#693).
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::panic, reason = "tests")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Runs the installer's copy step for `new` into `dest`, as dist's script would.
fn install(dir: &Path, new: &Path, dest: &Path) -> bool {
    let step = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/replace_running.ps1");
    let script = format!(
        "$ErrorActionPreference = 'Stop'\n$bin_path = '{}'\n$dest_dir = '{}'\n\
         $installed_file = 'openchef.exe'\n{}",
        new.display(),
        dest.display(),
        std::fs::read_to_string(step).unwrap()
    );
    let file = dir.join("install.ps1");
    std::fs::write(&file, script).unwrap();
    Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&file)
        .status()
        .unwrap()
        .success()
}

/// The renamed programs an update left in `dest`.
fn old(dest: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(dest).unwrap().map(|e| e.unwrap().path());
    files
        .filter(|p| p.extension().is_some_and(|e| e == "old"))
        .collect()
}

const CONFIG: &str = r#"
[pools.claude]
provider = "anthropic"
billing = "subscription"
plan_tier = "pro"

[agents.sonnet]
runtime = "claude"
model = "sonnet"
pool = "claude"
tier = "standard"

[quota]
probes = false
"#;

/// The daemon as a child process, ended with the test however it ends.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// Starts the daemon of `program` and waits until it answers.
fn start(program: &Path, home: &Path) -> Daemon {
    std::fs::create_dir(home).unwrap();
    std::fs::write(home.join("config.toml"), CONFIG).unwrap();
    let mut command = Command::new(program);
    command.args(["daemon", "run", "--home"]).arg(home);
    let daemon = Daemon(command.stdin(Stdio::null()).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    let answers = || {
        let mut status = Command::new(env!("CARGO_BIN_EXE_openchef"));
        status.args(["daemon", "status", "--home"]).arg(home);
        status.status().unwrap().success()
    };
    while !answers() {
        assert!(Instant::now() < deadline, "the daemon never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    daemon
}

#[test]
fn the_installer_updates_a_running_openchef() {
    let dir = tempfile::tempdir().unwrap();
    let (new, dest) = (dir.path().join("new"), dir.path().join("bin"));
    for d in [&new, &dest] {
        std::fs::create_dir(d).unwrap();
    }
    let (new, installed) = (new.join("openchef.exe"), dest.join("openchef.exe"));
    std::fs::copy(env!("CARGO_BIN_EXE_openchef"), &installed).unwrap();
    std::fs::write(&new, "new").unwrap();
    let running = start(&installed, &dir.path().join("home"));
    assert!(
        std::fs::write(&installed, "x").is_err(),
        "Windows keeps a running program"
    );

    let updated = install(dir.path(), &new, &dest);
    let left = old(&dest).len();
    let gone = install(dir.path(), &dir.path().join("missing.exe"), &dest);
    let kept = std::fs::read_to_string(&installed);
    drop(running);
    assert!(updated, "the update ran while the program did");
    assert_eq!(left, 1, "the running program was renamed");
    assert!(!gone, "a failed copy fails the install");
    assert_eq!(
        kept.unwrap(),
        "new",
        "a failed copy keeps what was installed"
    );

    assert!(install(dir.path(), &new, &dest));
    assert_eq!(
        old(&dest),
        Vec::<PathBuf>::new(),
        "a later update tidies up"
    );
}
