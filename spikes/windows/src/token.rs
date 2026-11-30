//! Part D building blocks: SIDs, restricted / low-integrity tokens, AppContainer, and a
//! `CreateProcess[AsUser]W` that runs a command line confined inside a Job Object and
//! captures its output.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL, LocalFree,
    SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, DuplicateTokenEx, FreeSid, GetLengthSid,
    GetTokenInformation, PSID, SECURITY_ATTRIBUTES,
    SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, SecurityImpersonation, SetTokenInformation,
    TOKEN_ALL_ACCESS, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TOKEN_USER, TokenIntegrityLevel,
    TokenLogonSid, TokenPrimary, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::ReadFile;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, CreateProcessW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

use windows_sys::Win32::System::SystemServices::{SE_GROUP_ENABLED, SE_GROUP_INTEGRITY};

use crate::job::Job;

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// An owned SID allocated by `ConvertStringSidToSidW` (LocalFree) or the isolation APIs
/// (FreeSid).
pub struct Sid {
    pub ptr: PSID,
    local: bool,
}

impl Sid {
    pub fn parse(s: &str) -> Self {
        let mut p: PSID = std::ptr::null_mut();
        // SAFETY: valid string and out pointer.
        let ok = unsafe { ConvertStringSidToSidW(wide(s).as_ptr(), &raw mut p) };
        assert!(ok != 0, "bad SID {s}: {}", io::Error::last_os_error());
        Self { ptr: p, local: true }
    }

    pub fn string(&self) -> String {
        sid_string(self.ptr)
    }
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: freed with the allocator that produced it.
        unsafe {
            if self.local {
                LocalFree(self.ptr as HLOCAL);
            } else {
                FreeSid(self.ptr);
            }
        }
    }
}

pub fn sid_string(p: PSID) -> String {
    let mut s: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: valid SID, out pointer.
    if unsafe { ConvertSidToStringSidW(p, &raw mut s) } == 0 {
        return "?".into();
    }
    // SAFETY: NUL-terminated string allocated by the call.
    let len = (0..).take_while(|&i| unsafe { *s.add(i) } != 0).count();
    // SAFETY: `len` u16 values are readable.
    let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(s, len) });
    // SAFETY: allocated by ConvertSidToStringSidW.
    unsafe { LocalFree(s as HLOCAL) };
    out
}

fn own_token() -> HANDLE {
    let mut t: HANDLE = std::ptr::null_mut();
    // SAFETY: pseudo-handle of this process, out pointer.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &raw mut t) };
    assert!(ok != 0, "OpenProcessToken: {}", io::Error::last_os_error());
    t
}

fn token_info(t: HANDLE, class: i32) -> Vec<u64> {
    let mut len = 0u32;
    // SAFETY: size query.
    unsafe { GetTokenInformation(t, class, std::ptr::null_mut(), 0, &raw mut len) };
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: buffer of `len` bytes, 8-byte aligned.
    let ok = unsafe { GetTokenInformation(t, class, buf.as_mut_ptr().cast(), len, &raw mut len) };
    assert!(ok != 0, "GetTokenInformation({class}): {}", io::Error::last_os_error());
    buf
}

/// The current user's SID as a string.
pub fn user_sid() -> String {
    let t = own_token();
    let buf = token_info(t, TokenUser);
    // SAFETY: buffer holds a TOKEN_USER.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let s = sid_string(user.User.Sid);
    // SAFETY: owned handle.
    unsafe { CloseHandle(t) };
    s
}

/// The logon-session SID (`S-1-5-5-x-y`).
pub fn logon_sid() -> String {
    let t = own_token();
    let buf = token_info(t, TokenLogonSid);
    // SAFETY: buffer holds a TOKEN_GROUPS with at least one entry.
    let groups = unsafe { &*buf.as_ptr().cast::<TOKEN_GROUPS>() };
    let s = sid_string(groups.Groups[0].Sid);
    // SAFETY: owned handle.
    unsafe { CloseHandle(t) };
    s
}

/// A fixed SID for "OpenChef sandbox" ACEs on the worktree. A real implementation
/// would derive one per task; the spike uses one constant so ACEs are easy to remove.
pub const SANDBOX_SID: &str = "S-1-5-21-4226489466-3233221357-1840467346-4242";

/// How the command is confined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    None,
    Restricted,
    /// Restricting SIDs without `Users` / `Authenticated Users`.
    Restricted2,
    LowIl,
    AppContainer,
}

impl Mode {
    pub fn parse(s: &str) -> Self {
        match s {
            "none" => Self::None,
            "restricted" => Self::Restricted,
            "restricted2" => Self::Restricted2,
            "lowil" => Self::LowIl,
            "appcontainer" => Self::AppContainer,
            other => panic!("unknown mode {other} (none|restricted|lowil|appcontainer)"),
        }
    }
}

/// Restricting SIDs: an access check passes only if both the normal SIDs and this list
/// grant it. System locations grant `Users`/`Everyone`; files under the profile grant
/// only the user SID, which is deliberately not in the list.
fn restricted_token(with_users: bool) -> HANDLE {
    let t = own_token();
    let mut list = vec![
        "S-1-1-0".to_owned(), // Everyone
        "S-1-5-12".into(),    // RESTRICTED
        logon_sid(),          // window station / desktop / console
        SANDBOX_SID.into(),   // ACE'd on the worktree
    ];
    if with_users {
        list.push("S-1-5-32-545".into()); // BUILTIN\Users
        list.push("S-1-5-11".into()); // Authenticated Users
    }
    let sids: Vec<Sid> = list
    .iter()
    .map(|s| Sid::parse(s))
    .collect();
    let entries: Vec<SID_AND_ATTRIBUTES> =
        sids.iter().map(|s| SID_AND_ATTRIBUTES { Sid: s.ptr, Attributes: 0 }).collect();
    let mut out: HANDLE = std::ptr::null_mut();
    // SAFETY: arrays valid for their counts; out pointer valid.
    let ok = unsafe {
        CreateRestrictedToken(
            t,
            DISABLE_MAX_PRIVILEGE,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            entries.len() as u32,
            entries.as_ptr(),
            &raw mut out,
        )
    };
    assert!(ok != 0, "CreateRestrictedToken: {}", io::Error::last_os_error());
    // SAFETY: owned handle.
    unsafe { CloseHandle(t) };
    out
}

fn low_il_token() -> HANDLE {
    let t = own_token();
    let mut dup: HANDLE = std::ptr::null_mut();
    // SAFETY: valid token, out pointer.
    let ok = unsafe {
        DuplicateTokenEx(t, TOKEN_ALL_ACCESS, std::ptr::null(), SecurityImpersonation, TokenPrimary, &raw mut dup)
    };
    assert!(ok != 0, "DuplicateTokenEx: {}", io::Error::last_os_error());
    let low = Sid::parse("S-1-16-4096");
    let label = TOKEN_MANDATORY_LABEL {
        Label: SID_AND_ATTRIBUTES { Sid: low.ptr, Attributes: SE_GROUP_INTEGRITY as u32 },
    };
    // SAFETY: `label` and the SID it points to outlive the call.
    let ok = unsafe {
        SetTokenInformation(
            dup,
            TokenIntegrityLevel,
            (&raw const label).cast(),
            (size_of::<TOKEN_MANDATORY_LABEL>() + GetLengthSid(low.ptr) as usize) as u32,
        )
    };
    assert!(ok != 0, "SetTokenInformation(IL): {}", io::Error::last_os_error());
    // SAFETY: owned handle.
    unsafe { CloseHandle(t) };
    dup
}

pub const CONTAINER: &str = "openchef.spike.s3";

/// The AppContainer SID for [`CONTAINER`], creating the profile on first use.
pub fn appcontainer_sid() -> Sid {
    let name = wide(CONTAINER);
    let mut sid: PSID = std::ptr::null_mut();
    // SAFETY: valid strings, no capabilities, out pointer.
    let hr = unsafe {
        CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), std::ptr::null(), 0, &raw mut sid)
    };
    if hr != 0 {
        // Already exists (HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)): derive it.
        // SAFETY: valid name, out pointer.
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &raw mut sid) };
        assert!(hr2 == 0, "AppContainer SID: create {hr:#x}, derive {hr2:#x}");
    }
    Sid { ptr: sid, local: false }
}

pub fn delete_appcontainer() {
    // SAFETY: valid name.
    let hr = unsafe { DeleteAppContainerProfile(wide(CONTAINER).as_ptr()) };
    println!("DeleteAppContainerProfile: {hr:#x}");
}

/// The environment block: the current environment with `overrides`, sorted as
/// `CreateProcess` expects.
fn env_block(overrides: &[(String, String)]) -> Vec<u16> {
    let mut vars: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| !overrides.iter().any(|(o, _)| o.eq_ignore_ascii_case(k)))
        .collect();
    vars.extend(overrides.iter().cloned());
    vars.sort_by_key(|(k, _)| k.to_uppercase());
    let mut out = Vec::new();
    for (k, v) in vars {
        out.extend(format!("{k}={v}").encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

/// What a confined command did.
pub struct Outcome {
    pub code: Option<u32>,
    pub output: String,
}

/// Runs `cmdline` in `cwd` under `mode`, inside a fresh Job Object, for at most
/// `timeout_s` seconds.
pub fn run(mode: Mode, cmdline: &str, cwd: &Path, env: &[(String, String)], timeout_s: u32) -> Outcome {
    // Pipe for stdout+stderr; only the write end is inheritable.
    let mut sa: SECURITY_ATTRIBUTES = unsafe { std::mem::zeroed() };
    sa.nLength = size_of::<SECURITY_ATTRIBUTES>() as u32;
    sa.bInheritHandle = 1;
    let (mut rd, mut wr): (HANDLE, HANDLE) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: out pointers and attributes valid.
    assert!(unsafe { CreatePipe(&raw mut rd, &raw mut wr, &raw const sa, 0) } != 0);
    // SAFETY: valid handle.
    unsafe { SetHandleInformation(rd, HANDLE_FLAG_INHERIT, 0) };

    // Attribute list: handle list (+ security capabilities for AppContainer).
    let container = (mode == Mode::AppContainer).then(appcontainer_sid);
    let caps_sids: Vec<Sid> = if container.is_some() {
        vec![Sid::parse("S-1-15-3-1")] // internetClient
    } else {
        Vec::new()
    };
    let mut cap_attrs: Vec<SID_AND_ATTRIBUTES> = caps_sids
        .iter()
        .map(|s| SID_AND_ATTRIBUTES { Sid: s.ptr, Attributes: SE_GROUP_ENABLED as u32 })
        .collect();
    let caps = SECURITY_CAPABILITIES {
        AppContainerSid: container.as_ref().map_or(std::ptr::null_mut(), |s| s.ptr),
        Capabilities: cap_attrs.as_mut_ptr(),
        CapabilityCount: cap_attrs.len() as u32,
        Reserved: 0,
    };
    let n_attrs = if container.is_some() { 2 } else { 1 };
    let mut size = 0usize;
    // SAFETY: size query.
    unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), n_attrs, 0, &raw mut size) };
    let mut attr_buf = vec![0u64; size.div_ceil(8)];
    let attrs: LPPROC_THREAD_ATTRIBUTE_LIST = attr_buf.as_mut_ptr().cast();
    // SAFETY: buffer of `size` bytes.
    assert!(unsafe { InitializeProcThreadAttributeList(attrs, n_attrs, 0, &raw mut size) } != 0);
    let handles = [wr];
    // SAFETY: `handles` outlives the process creation below.
    let ok = unsafe {
        UpdateProcThreadAttribute(
            attrs,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            handles.as_ptr().cast(),
            size_of_val(&handles),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(ok != 0, "handle list: {}", io::Error::last_os_error());
    if container.is_some() {
        // SAFETY: `caps` outlives the process creation below.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&raw const caps).cast(),
                size_of::<SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(ok != 0, "security capabilities: {}", io::Error::last_os_error());
    }

    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdOutput = wr;
    si.StartupInfo.hStdError = wr;
    si.StartupInfo.hStdInput = std::ptr::null_mut();
    si.lpAttributeList = attrs;
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let mut cmd = wide(cmdline);
    let cwd_w = wide(cwd);
    let envb = env_block(env);
    let flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
    let token = match mode {
        Mode::Restricted => Some(restricted_token(true)),
        Mode::Restricted2 => Some(restricted_token(false)),
        Mode::LowIl => Some(low_il_token()),
        Mode::None | Mode::AppContainer => None,
    };
    // SAFETY: every pointer is valid for the duration of the call.
    let ok = unsafe {
        match token {
            Some(t) => CreateProcessAsUserW(
                t,
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                envb.as_ptr().cast(),
                cwd_w.as_ptr(),
                &raw const si.StartupInfo,
                &raw mut pi,
            ),
            None => CreateProcessW(
                std::ptr::null(),
                cmd.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
                flags,
                envb.as_ptr().cast(),
                cwd_w.as_ptr(),
                &raw const si.StartupInfo,
                &raw mut pi,
            ),
        }
    };
    let create_err = if ok == 0 { Some(io::Error::last_os_error()) } else { None };
    // SAFETY: list initialized above; our copy of the write end is no longer needed.
    unsafe {
        DeleteProcThreadAttributeList(attrs);
        CloseHandle(wr);
        if let Some(t) = token {
            CloseHandle(t);
        }
    }
    if let Some(e) = create_err {
        // SAFETY: owned handle.
        unsafe { CloseHandle(rd) };
        return Outcome { code: None, output: format!("CreateProcess failed: {e}") };
    }
    let job = Job::new().expect("job");
    job.adopt_suspended(pi.hProcess).expect("assign + resume");

    let rd_addr = rd as usize;
    let reader = std::thread::spawn(move || {
        let rd = rd_addr as HANDLE;
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let mut n = 0u32;
            // SAFETY: valid handle and buffer.
            let ok = unsafe { ReadFile(rd, buf.as_mut_ptr(), buf.len() as u32, &raw mut n, std::ptr::null_mut()) };
            if ok == 0 || n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        // SAFETY: owned handle.
        unsafe { CloseHandle(rd) };
        String::from_utf8_lossy(&out).into_owned()
    });
    // SAFETY: valid process handle.
    let w = unsafe { WaitForSingleObject(pi.hProcess, timeout_s * 1000) };
    let mut code = 0u32;
    if w == WAIT_TIMEOUT {
        // SAFETY: valid handle.
        unsafe { TerminateProcess(pi.hProcess, 124) };
    }
    // SAFETY: valid handle and out pointer.
    unsafe { GetExitCodeProcess(pi.hProcess, &raw mut code) };
    drop(job); // kills anything left in the tree, which also closes the pipe
    let output = reader.join().unwrap_or_default();
    // SAFETY: owned handles.
    unsafe {
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
    }
    let _ = (WAIT_OBJECT_0, GetLastError);
    Outcome { code: Some(code), output: if w == WAIT_TIMEOUT { format!("{output}\n[TIMEOUT]") } else { output } }
}

/// Adds (or, with `grant = false`, removes) an inheritable ACE for `sid` on `path`, like
/// `icacls /grant`, but for any SID (icacls refuses SIDs it cannot map to a name).
pub fn ace(path: &Path, sid: &str, mask: u32, grant: bool) -> io::Result<()> {
    use windows_sys::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, REVOKE_ACCESS, SE_FILE_OBJECT,
        SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SUB_CONTAINERS_AND_OBJECTS_INHERIT};
    let p = wide(path);
    let s = Sid::parse(sid);
    let mut old: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: valid path, out pointers.
    let rc = unsafe {
        GetNamedSecurityInfoW(p.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(),
            std::ptr::null_mut(), &raw mut old, std::ptr::null_mut(), &raw mut sd)
    };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: if grant { GRANT_ACCESS } else { REVOKE_ACCESS },
        grfInheritance: if path.is_dir() { SUB_CONTAINERS_AND_OBJECTS_INHERIT } else { 0 },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: s.ptr.cast(),
        },
    };
    let mut new: *mut ACL = std::ptr::null_mut();
    // SAFETY: one valid entry, old ACL from the descriptor.
    let rc = unsafe { SetEntriesInAclW(1, &raw const ea, old, &raw mut new) };
    if rc != 0 {
        unsafe { LocalFree(sd as HLOCAL) };
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    // SAFETY: valid path and ACL.
    let rc = unsafe {
        SetNamedSecurityInfoW(p.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(),
            std::ptr::null_mut(), new, std::ptr::null())
    };
    // SAFETY: both allocated by the calls above.
    unsafe {
        LocalFree(new as HLOCAL);
        LocalFree(sd as HLOCAL);
    }
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}
