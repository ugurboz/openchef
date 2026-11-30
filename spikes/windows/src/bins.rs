//! Where the agent CLIs live on this machine (Part A.1), and a scratch workspace.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Every match of `name` on `PATH`, trying each `PATHEXT` extension like `cmd.exe` does.
pub fn which_all(name: &str) -> Vec<PathBuf> {
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(str::to_owned)
        .collect();
    let mut out = Vec::new();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        for ext in &exts {
            let p = dir.join(format!("{name}{ext}"));
            if p.is_file() {
                out.push(p);
            }
        }
    }
    out
}

/// The native executable to start for `name`. npm installs `codex` as a `.cmd`/`.ps1`
/// shim around `node codex.js`, which in turn starts a vendored `codex.exe`; OpenChef
/// must start that `.exe` itself (see findings, Part A.1).
pub fn native(name: &str) -> Option<PathBuf> {
    let all = which_all(name);
    if let Some(exe) = all.iter().find(|p| has_ext(p, "exe")) {
        return Some(exe.clone());
    }
    let shim = all.iter().find(|p| has_ext(p, "cmd"))?;
    let vendor = shim
        .parent()?
        .join("node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
    vendor.is_file().then_some(vendor)
}

fn has_ext(p: &Path, ext: &str) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

/// A fresh git repository under the user profile (agy refuses the temp tree, D-015).
pub fn workspace(name: &str) -> PathBuf {
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let ws = home.join(".openchef-spike").join(name);
    let _ = std::fs::remove_dir_all(&ws);
    std::fs::create_dir_all(&ws).unwrap_or_else(|e| panic!("mkdir {}: {e}", ws.display()));
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(&ws)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "git init failed");
    ws
}
