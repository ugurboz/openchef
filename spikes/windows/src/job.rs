//! Job Objects and process listing (Part B). The spawn sequence is the one
//! `openchef-procs` uses: create suspended, assign to a `KILL_ON_JOB_CLOSE` job, resume.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::process::{Child, Command};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, STILL_ACTIVE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
    TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_PROCESS_GROUP, CREATE_SUSPENDED, GetExitCodeProcess, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// A Job Object that kills every process in it when its last handle closes.
pub struct Job(pub HANDLE);

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY: anonymous job, no attributes.
        let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: all-zero is a valid value of this plain C struct.
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` lives for the call and has the size passed.
        let ok = unsafe {
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(h))
    }

    /// Starts `cmd` inside the job; it never runs outside it.
    pub fn spawn(&self, cmd: &mut Command) -> io::Result<Child> {
        cmd.creation_flags(CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP);
        let child = cmd.spawn()?;
        self.adopt_suspended(child.as_raw_handle())?;
        Ok(child)
    }

    /// Assigns a suspended process and resumes it.
    pub fn adopt_suspended(&self, process: HANDLE) -> io::Result<()> {
        // SAFETY: both handles are valid for the call.
        if unsafe { AssignProcessToJobObject(self.0, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the process handle has full access (we created it).
        let status = unsafe { NtResumeProcess(process) };
        if status != 0 {
            return Err(io::Error::other(format!("NtResumeProcess {status:#x}")));
        }
        Ok(())
    }

    /// The pids the kernel lists as members of the job.
    pub fn pids(&self) -> io::Result<Vec<u32>> {
        // Header (two u32) + up to 1024 ULONG_PTR ids.
        let mut buf = vec![0usize; 2 + 1024];
        let len = (buf.len() * size_of::<usize>()) as u32;
        // SAFETY: `buf` is writable for `len` bytes and suitably aligned.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // Layout: DWORD NumberOfAssignedProcesses, DWORD NumberOfProcessIdsInList, ids.
        let in_list = (buf[0] >> 32) as usize;
        Ok(buf[1..=in_list].iter().map(|&p| p as u32).collect())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: owned handle, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// One process from a Toolhelp snapshot.
#[derive(Debug, Clone)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub exe: String,
}

/// Every process on the machine.
pub fn snapshot() -> io::Result<Vec<Proc>> {
    // SAFETY: plain snapshot call.
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut out = Vec::new();
    // SAFETY: zeroed is valid; dwSize set as the API requires.
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    // SAFETY: `snap` valid, `e` valid and sized.
    let mut more = unsafe { Process32FirstW(snap, &raw mut e) } != 0;
    while more {
        let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
        out.push(Proc {
            pid: e.th32ProcessID,
            ppid: e.th32ParentProcessID,
            exe: String::from_utf16_lossy(&e.szExeFile[..n]),
        });
        // SAFETY: as above.
        more = unsafe { Process32NextW(snap, &raw mut e) } != 0;
    }
    // SAFETY: owned handle.
    unsafe { CloseHandle(snap) };
    Ok(out)
}

/// `root` and every process descended from it (by parent pid, so only valid while the
/// tree is alive; pid reuse is ignored in a spike).
pub fn tree(root: u32, procs: &[Proc]) -> Vec<Proc> {
    let mut by_parent: BTreeMap<u32, Vec<&Proc>> = BTreeMap::new();
    for p in procs {
        if p.pid != p.ppid {
            by_parent.entry(p.ppid).or_default().push(p);
        }
    }
    let mut seen = BTreeSet::new();
    let mut out: Vec<Proc> = procs.iter().filter(|p| p.pid == root).cloned().collect();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        if !seen.insert(pid) {
            continue;
        }
        for c in by_parent.get(&pid).into_iter().flatten() {
            out.push((*c).clone());
            stack.push(c.pid);
        }
    }
    out
}

/// Whether `pid` names a running process.
pub fn alive(pid: u32) -> bool {
    // SAFETY: OpenProcess only reads its arguments.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: valid handle and out pointer.
    let ok = unsafe { GetExitCodeProcess(h, &raw mut code) };
    // SAFETY: owned handle.
    unsafe { CloseHandle(h) };
    ok != 0 && code == STILL_ACTIVE as u32
}
