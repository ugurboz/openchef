//! The part of the Windows installer that is ours (`scripts/replace_running.ps1`, put into
//! dist's script at release): it updates an OpenChef that is running (#693).
#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::panic, reason = "tests")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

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
    let mut running = Command::new(&installed)
        .args(["daemon", "run", "--home"])
        .arg(dir.path().join("home"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(running.try_wait().unwrap().is_none(), "the daemon runs");
    assert!(
        std::fs::write(&installed, "x").is_err(),
        "Windows keeps a running program"
    );

    let updated = install(dir.path(), &new, &dest);
    let left = old(&dest).len();
    let gone = install(dir.path(), &dir.path().join("missing.exe"), &dest);
    let kept = std::fs::read_to_string(&installed);
    running.kill().unwrap();
    running.wait().unwrap();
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
