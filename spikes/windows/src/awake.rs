//! Part E (S5): `SetThreadExecutionState` while a long command runs.
//!
//! `awake <secs>` holds `ES_CONTINUOUS | ES_SYSTEM_REQUIRED` for `secs`, prints what
//! `powercfg /requests` reports, the power source and the lid-close action, and logs a
//! heartbeat every 10 s; a gap in the heartbeat means the machine slept anyway.

use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::Win32::System::Power::{
    ES_CONTINUOUS, ES_SYSTEM_REQUIRED, GetSystemPowerStatus, SYSTEM_POWER_STATUS,
    SetThreadExecutionState,
};

fn sh(cmd: &str, args: &[&str]) -> String {
    Command::new(cmd)
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_else(|e| format!("{cmd}: {e}"))
}

fn power() -> String {
    // SAFETY: zeroed is a valid out struct.
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: valid out pointer.
    unsafe { GetSystemPowerStatus(&raw mut s) };
    let src = match s.ACLineStatus {
        0 => "battery",
        1 => "AC",
        _ => "unknown",
    };
    format!("{src}, battery {}%", s.BatteryLifePercent)
}

pub fn run(secs: u64) {
    println!("power: {}", power());
    let lid = sh("powercfg", &["/q", "SCHEME_CURRENT", "SUB_BUTTONS", "LIDACTION"]);
    for l in lid.lines().filter(|l| l.contains("Current") || l.contains("Index")) {
        println!("lid action: {}", l.trim());
    }
    // SAFETY: plain call; the state is per thread and cleared below.
    let prev = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    println!("SetThreadExecutionState -> previous {prev:#x} (0 = failed)");
    println!("powercfg /requests:\n{}", sh("powercfg", &["/requests"]));
    let t0 = Instant::now();
    let mut last = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_secs(10));
        let gap = last.elapsed();
        last = Instant::now();
        let wall = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let note = if gap > Duration::from_secs(20) { "  <-- GAP: the machine slept" } else { "" };
        println!("heartbeat t={:>5}s epoch={wall} power={}{note}", t0.elapsed().as_secs(), power());
    }
    // SAFETY: as above.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    println!("released");
}
