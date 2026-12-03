//! TEMPORARY (#117): why a confined `cmd.exe` on the CI runner cannot open `nul` or
//! start a child. Always fails so nextest prints the report; removed with the fix.
#![cfg(windows)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm,
    clippy::format_push_string
)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use openchef_sandbox::{HELPER_COMMAND, Policy, release};

const HELPER: &str = env!("CARGO_BIN_EXE_sandbox-test-helper");

const SDDL: &str = r#"
Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class Sd {
  [DllImport("kernel32.dll", SetLastError=true, CharSet=CharSet.Unicode)] static extern IntPtr CreateFileW(string n, uint a, uint s, IntPtr sa, uint d, uint f, IntPtr t);
  [DllImport("advapi32.dll", SetLastError=true)] static extern bool GetKernelObjectSecurity(IntPtr h, uint info, byte[] sd, uint len, out uint need);
  [DllImport("advapi32.dll", SetLastError=true, CharSet=CharSet.Unicode)] static extern bool ConvertSecurityDescriptorToStringSecurityDescriptorW(byte[] sd, uint rev, uint info, out IntPtr s, out uint len);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  public static string Of(string path) {
    IntPtr h = CreateFileW(path, 0x00020000, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero);
    if (h == new IntPtr(-1)) return "open failed " + Marshal.GetLastWin32Error();
    uint need; byte[] buf = new byte[8192]; uint info = 4 | 0x10;
    bool ok = GetKernelObjectSecurity(h, info, buf, 8192, out need);
    int err = Marshal.GetLastWin32Error();
    CloseHandle(h);
    if (!ok) return "get failed " + err;
    IntPtr s; uint l;
    if (!ConvertSecurityDescriptorToStringSecurityDescriptorW(buf, 1, info, out s, out l)) return "convert failed";
    return Marshal.PtrToStringUni(s);
  }
}
'@
foreach ($p in '\\.\NUL', '\\?\GLOBALROOT\Device\Null', '\\?\GLOBALROOT\Device\ConDrv', '\\.\CONOUT$', '\\.\CONIN$') { Write-Output "$p  $([Sd]::Of($p))" }
"#;

const PROBES: &str = r#"
function T($n, $b) { try { $r = & $b; Write-Output "$n ok $r" } catch { $e = $_.Exception; while ($e.InnerException) { $e = $e.InnerException }; Write-Output "$n FAIL $($e.GetType().Name) hr=$('{0:x}' -f $e.HResult) native=$($e.NativeErrorCode) $($e.Message)" } }
Write-Output "cwd $([Environment]::CurrentDirectory)"
T 'open \\.\NUL write' { $f = [IO.File]::Open('\\.\NUL', 'Open', 'Write'); $f.Close() }
T 'open NUL read' { $f = [IO.File]::Open('NUL', 'Open', 'Read'); $f.Close() }
T 'spawn cmd' { $i = New-Object Diagnostics.ProcessStartInfo 'C:\Windows\System32\cmd.exe', '/d /c exit 5'; $i.UseShellExecute = $false; $p = [Diagnostics.Process]::Start($i); $p.WaitForExit(); $p.ExitCode }
T 'spawn cmd redirected' { $i = New-Object Diagnostics.ProcessStartInfo 'C:\Windows\System32\cmd.exe', '/d /c exit 5'; $i.UseShellExecute = $false; $i.RedirectStandardOutput = $true; $i.RedirectStandardInput = $true; $i.RedirectStandardError = $true; $p = [Diagnostics.Process]::Start($i); $p.WaitForExit(); $p.ExitCode }
T 'spawn whoami' { $i = New-Object Diagnostics.ProcessStartInfo 'C:\Windows\System32\whoami.exe', '/groups'; $i.UseShellExecute = $false; $i.RedirectStandardOutput = $true; $p = [Diagnostics.Process]::Start($i); $o = $p.StandardOutput.ReadToEnd(); $p.WaitForExit(); "$($p.ExitCode) $o" }
"#;

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn powershell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

fn show(label: &str, out: &Output) -> String {
    format!(
        "\n### {label}: {:?}\n{}\n{}",
        out.status.code(),
        text(&out.stdout).trim(),
        text(&out.stderr).trim()
    )
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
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
    let mut report = String::new();
    let sddl = script(&ws, "sddl.ps1", SDDL);
    let probes = script(&ws, "probes.ps1", PROBES);
    let ps = |file: &Path| {
        vec![
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            file.as_os_str().to_owned(),
        ]
    };
    let unconfined = Command::new(powershell())
        .args(ps(&sddl))
        .current_dir(&ws)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    report += &show("unconfined sddl", &unconfined);
    let unconfined = Command::new(powershell())
        .args(ps(&probes))
        .current_dir(&ws)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    report += &show("unconfined probes", &unconfined);
    let json = serde_json::to_string(&policy).unwrap();
    for stdin in ["null", "piped"] {
        let mut c = Command::new(HELPER);
        c.args([HELPER_COMMAND, "--policy", &json, "--"])
            .arg(powershell())
            .args(ps(&probes))
            .current_dir(&ws);
        if stdin == "null" {
            c.stdin(Stdio::null());
        } else {
            c.stdin(Stdio::piped());
        }
        let out = c.output().unwrap();
        report += &show(&format!("confined probes, stdin {stdin}"), &out);
    }
    release(&policy).unwrap();
    panic!("diagnosis report:{report}");
}
