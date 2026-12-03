//! TEMPORARY (#117): is the runner's closed `\Device\Null` the one cause of the
//! confined `cmd.exe` failures? Always fails so nextest prints the report.
#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm,
    clippy::format_push_string,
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
    let mut sd = std::ptr::null_mut();
    // SAFETY: NUL-terminated SDDL; `sd` receives a LocalAlloc'd descriptor.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(CLIENT_NULL).as_ptr(),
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
            wide(r"\\.\NUL").as_ptr(),
            0x0004_0000,
            7,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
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
    format!(
        "\n### {label}: {:?}\n{}\n{}",
        out.status.code(),
        text(&out.stdout).trim(),
        text(&out.stderr).trim()
    )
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
        Command::new(HELPER)
            .args([HELPER_COMMAND, "--policy", &json, "--"])
            .arg(&cmd)
            .args(["/d", "/s", "/c", script])
            .current_dir(&ws)
            .stdin(Stdio::piped())
            .output()
            .unwrap()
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
    let reg = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\reg.exe");
    let safer = r"HKLM\SOFTWARE\Policies\Microsoft\Windows\Safer";
    let ps = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let acl = Command::new(&ps)
        .args([
            "-NoProfile",
            "-Command",
            r"(Get-Acl 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Safer\codeidentifiers').Sddl; (Get-Acl 'HKLM:\SOFTWARE\Policies\Microsoft\Windows').Sddl",
        ])
        .output()
        .unwrap();
    report += &show("safer acl", &acl);
    report += &show(
        "confined read of safer",
        &run(
            r"C:\Windows\System32\reg.exe query HKLM\SOFTWARE\Policies\Microsoft\Windows\Safer /s",
        ),
    );
    report += &show(
        "export safer",
        &Command::new(&reg)
            .args([
                "export",
                safer,
                &ws.join("safer.reg").to_string_lossy(),
                "/y",
            ])
            .output()
            .unwrap(),
    );
    report += &show(
        "delete safer",
        &Command::new(&reg)
            .args(["delete", safer, "/f"])
            .output()
            .unwrap(),
    );
    for s in scripts {
        report += &show(&format!("after SRP: {s}"), &run(s));
    }
    report += &show(
        "restore safer",
        &Command::new(&reg)
            .args(["import", &ws.join("safer.reg").to_string_lossy()])
            .output()
            .unwrap(),
    );
    report += &show(
        "after restore: child",
        &run(r"C:\Windows\System32\cmd.exe /d /c exit 5"),
    );
    release(&policy).unwrap();
    panic!("diagnosis report:{report}");
}
