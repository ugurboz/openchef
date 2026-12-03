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
    let ps = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let posh = |script: &str| {
        Command::new(&ps)
            .args(["-NoProfile", "-Command", script])
            .output()
            .unwrap()
    };
    // Process Monitor records which call of the confined cmd.exe is denied.
    let pm_dir = tempfile::tempdir().unwrap();
    let pm = pm_dir.path().join("pm.exe");
    let pml = pm_dir.path().join("trace.pml");
    let csv = pm_dir.path().join("trace.csv");
    report += &show(
        "download procmon",
        &posh(&format!(
            "[Net.ServicePointManager]::SecurityProtocol = 'Tls12'; Invoke-WebRequest https://live.sysinternals.com/Procmon64.exe -OutFile '{}' -UseBasicParsing; 'ok'",
            pm.display()
        )),
    );
    let mut capture = Command::new(&pm)
        .args(["/AcceptEula", "/Quiet", "/Minimized", "/BackingFile"])
        .arg(&pml)
        .spawn()
        .unwrap();
    report += &show(
        "wait for idle",
        &Command::new(&pm)
            .args(["/AcceptEula", "/WaitForIdle"])
            .output()
            .unwrap(),
    );
    report += &show(
        "traced child",
        &run(r"C:\Windows\System32\cmd.exe /d /c exit 5"),
    );
    report += &show(
        "terminate",
        &Command::new(&pm)
            .args(["/AcceptEula", "/Terminate"])
            .output()
            .unwrap(),
    );
    for _ in 0..60 {
        if capture.try_wait().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    drop(capture.kill());
    report += &show(
        "convert",
        &Command::new(&pm)
            .args(["/AcceptEula", "/Quiet", "/OpenLog"])
            .arg(&pml)
            .arg("/SaveAs")
            .arg(&csv)
            .output()
            .unwrap(),
    );
    report += &show(
        "denied or process calls",
        &posh(&format!(
            "$r = Import-Csv '{}'; \"rows: $($r.Count)\"; $r | Where-Object {{ ($_.'Process Name' -in 'cmd.exe','sandbox-test-helper.exe','whoami.exe') -and ($_.Result -match 'DENIED|PRIVILEGE|BAD_IMPERSONATION|NOT_SUPPORTED' -or $_.Operation -match 'Process') }} | Select-Object -First 60 | ForEach-Object {{ \"$($_.'Process Name') $($_.PID) | $($_.Operation) | $($_.Path) | $($_.Result) | $($_.Detail)\" }}",
            csv.display()
        )),
    );
    release(&policy).unwrap();
    panic!("diagnosis report:{report}");
}
