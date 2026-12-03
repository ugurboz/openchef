//! TEMPORARY (#117): is the runner's closed `\Device\Null` the one cause of the
//! confined `cmd.exe` failures? Always fails so nextest prints the report.
#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm,
    clippy::format_push_string,
    clippy::too_many_lines,
    clippy::print_stdout,
    unsafe_code
)]

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use openchef_sandbox::{HELPER_COMMAND, Policy, release};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetKernelObjectSecurity};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};

const HELPER: &str = env!("CARGO_BIN_EXE_sandbox-test-helper");

/// Windows 11's DACL of `\Device\Null`: the Server image lacks its last two ACEs.
const CLIENT_NULL: &str = "D:(A;;0x1201bf;;;WD)(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1200a9;;;RC)(A;;0x1201bf;;;AC)(A;;0x1201bf;;;S-1-15-2-2)";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn open_null_to_app_containers() -> String {
    set_dacl(r"\\.\NUL", CLIENT_NULL, 0)
}

/// Sets `path`'s DACL to `sddl` on its handle: no inheritance is propagated below it.
fn set_dacl(path: &str, sddl: &str, flags: u32) -> String {
    let mut sd = std::ptr::null_mut();
    // SAFETY: NUL-terminated SDDL; `sd` receives a LocalAlloc'd descriptor.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl).as_ptr(),
            1,
            &raw mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return format!("convert: {}", std::io::Error::last_os_error());
    }
    // SAFETY: NUL-terminated path; WRITE_DAC only.
    let h = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            0x0004_0000,
            7,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return format!("open: {}", std::io::Error::last_os_error());
    }
    // SAFETY: a valid handle and descriptor.
    let set = unsafe { SetKernelObjectSecurity(h, DACL_SECURITY_INFORMATION, sd) };
    let err = std::io::Error::last_os_error();
    // SAFETY: owned handle and allocation, freed once.
    unsafe {
        CloseHandle(h);
        LocalFree(sd.cast());
    }
    if set == 0 {
        format!("set: {err}")
    } else {
        "set".to_owned()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn show(label: &str, out: &Output) -> String {
    let s = format!(
        "\n### {label}: {:?}\n{}\n{}",
        out.status.code(),
        text(&out.stdout).trim(),
        text(&out.stderr).trim()
    );
    // Printed as it goes: a hang still shows what ran before it.
    println!("{s}");
    s
}

/// Runs `cmd` for at most 20 s; a hung one is killed and reported with no exit code.
fn bounded(cmd: &mut Command) -> Output {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let o = std::thread::spawn(move || {
        let mut v = Vec::new();
        drop(std::io::Read::read_to_end(&mut out, &mut v));
        v
    });
    let e = std::thread::spawn(move || {
        let mut v = Vec::new();
        drop(std::io::Read::read_to_end(&mut err, &mut v));
        v
    });
    let mut status = None;
    for _ in 0..80 {
        if let Some(st) = child.try_wait().unwrap() {
            status = Some(st);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    let status = status.unwrap_or_else(|| {
        drop(child.kill());
        child.wait().unwrap()
    });
    let mut stderr = e.join().unwrap();
    if status.code() == Some(1) && stderr.is_empty() {
        stderr.extend_from_slice(b"(exit 1)");
    }
    Output {
        status,
        stdout: o.join().unwrap(),
        stderr,
    }
}

#[test]
fn zz_runner_diagnosis() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let home = PathBuf::from(home.to_str().unwrap().trim_start_matches(r"\\?\"));
    let ws = home.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let policy = Policy {
        home: home.clone(),
        writable: vec![ws.clone()],
        readable: Vec::new(),
        private: Vec::new(),
    };
    let json = serde_json::to_string(&policy).unwrap();
    let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
    let run = |script: &str| {
        bounded(
            Command::new(HELPER)
                .args([HELPER_COMMAND, "--policy", &json, "--"])
                .arg(&cmd)
                .args(["/d", "/s", "/c", script])
                .current_dir(&ws),
        )
    };
    let scripts = [
        "echo x> nul",
        r"C:\Windows\System32\cmd.exe /d /c exit 5",
        r"C:\Windows\System32\whoami.exe",
    ];
    let mut report = String::new();
    for s in scripts {
        report += &show(&format!("before: {s}"), &run(s));
    }
    report += &format!("\n### open NUL: {}", open_null_to_app_containers());
    for s in scripts {
        report += &show(&format!("after NUL: {s}"), &run(s));
    }
    // cmd.exe's IsDriveLocked calls GetVolumeInformationW("C:\") before it runs a
    // program: which access to the volume root does an AppContainer need?
    let ps = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let root = bounded(Command::new(&ps).args([
        "-NoProfile",
        "-Command",
        r"[System.IO.Directory]::GetAccessControl('C:\').GetSecurityDescriptorSddlForm('Access')",
    ]));
    report += &show("root sddl", &root);
    let base = text(&root.stdout).trim().to_owned();
    for ace in [
        "(A;;0x100080;;;AC)",
        "(A;;0x1200a9;;;AC)",
        "(A;;0x1301bf;;;AC)",
    ] {
        let backup = 0x0200_0000;
        report += &format!(
            "\n### grant {ace}: {}",
            set_dacl(r"C:\", &format!("{base}{ace}"), backup)
        );
        for s in scripts {
            report += &show(&format!("after {ace}: {s}"), &run(s));
        }
        report += &format!("\n### restore: {}", set_dacl(r"C:\", &base, backup));
    }
    report += &show(
        "after restore: child",
        &run(r"C:\Windows\System32\cmd.exe /d /c exit 5"),
    );
    release(&policy).unwrap();
    panic!("diagnosis report:{report}");
}
