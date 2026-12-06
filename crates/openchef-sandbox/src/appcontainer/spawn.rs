//! Starting a process inside an `AppContainer` (S3 Part D): `CreateProcessW` with
//! `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`. The new process and everything it
//! starts carry the `AppContainer` token; it also stays in the caller's Job Object.

use std::io;
use std::path::Path;

use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    WAIT_FAILED,
};
use windows_sys::Win32::Security::{SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::SystemServices::SE_GROUP_ENABLED;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::sid::Sid;

/// Who runs and with what.
pub(crate) struct Launch<'a> {
    /// The executable, absolute.
    pub(crate) program: &'a Path,
    /// The NUL-terminated command line.
    pub(crate) command_line: Vec<u16>,
    /// The `AppContainer`.
    pub(crate) container: &'a Sid,
    /// The capabilities the process holds.
    pub(crate) capabilities: &'a [Sid],
    /// The working directory; this process's when `None`.
    pub(crate) dir: Option<&'a Path>,
    /// Whether the process gets this process's stdin, stdout and stderr; otherwise it
    /// inherits no handle at all.
    pub(crate) stdio: bool,
}

/// An initialized attribute list, deleted on drop.
struct Attributes {
    buf: Vec<u64>,
}

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut size = 0usize;
        // SAFETY: a size query: no list, `size` receives the required size. It fails
        // with ERROR_INSUFFICIENT_BUFFER by design.
        let _size_query = unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), count, 0, &raw mut size)
        };
        let mut buf = vec![0u64; size.div_ceil(8)];
        // SAFETY: `buf` is writable for at least `size` bytes.
        let ok = unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), count, 0, &raw mut size)
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { buf })
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr().cast()
    }

    /// Sets `attribute` to the `size` bytes at `value`.
    ///
    /// # Safety
    ///
    /// `value` must stay valid and unchanged until the process is created.
    unsafe fn set(
        &mut self,
        attribute: usize,
        value: *const core::ffi::c_void,
        size: usize,
    ) -> io::Result<()> {
        let list = self.list();
        // SAFETY: `list` was initialized; the caller keeps `value` alive.
        let ok = unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                attribute,
                value,
                size,
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        let list = self.list();
        // SAFETY: initialized in `new`, deleted once.
        unsafe { DeleteProcThreadAttributeList(list) };
    }
}

/// An owned handle, closed on drop.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: owned by this value, closed once.
        let _closed = unsafe { CloseHandle(self.0) };
    }
}

/// This process's standard handles, distinct and made inheritable.
fn std_handles() -> io::Result<[HANDLE; 3]> {
    let mut out = [std::ptr::null_mut(); 3];
    for (slot, which) in out
        .iter_mut()
        .zip([STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE])
    {
        // SAFETY: GetStdHandle has no preconditions.
        let h = unsafe { GetStdHandle(which) };
        if h.is_null() || h == INVALID_HANDLE_VALUE {
            continue;
        }
        // SAFETY: `h` is one of this process's standard handles.
        if unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0 {
            return Err(io::Error::last_os_error());
        }
        *slot = h;
    }
    Ok(out)
}

/// This process's environment as a `CreateProcessW` block, sorted by name. Passing it
/// explicitly keeps `TEMP`, `TMP` and `LOCALAPPDATA` as the sandbox set them: with a
/// null block Windows points them into the `AppContainer`'s profile, which every
/// sandboxed process shares.
fn environment_block() -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os().collect();
    vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut out = Vec::new();
    for (k, v) in vars {
        out.extend(k.encode_wide());
        out.push(u16::from(b'='));
        out.extend(v.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        // An empty block is still two NULs.
        out.push(0);
    }
    out.push(0);
    out
}

/// Starts `launch` and waits for it; returns its exit code.
pub(crate) fn run(launch: &Launch<'_>) -> io::Result<u32> {
    let mut caps: Vec<SID_AND_ATTRIBUTES> = launch
        .capabilities
        .iter()
        .map(|s| SID_AND_ATTRIBUTES {
            Sid: s.as_psid(),
            Attributes: u32::try_from(SE_GROUP_ENABLED).unwrap_or(0),
        })
        .collect();
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: launch.container.as_psid(),
        // An empty list must be null: `CreateProcessW` rejects a dangling pointer with
        // ERROR_INVALID_PARAMETER.
        Capabilities: if caps.is_empty() {
            std::ptr::null_mut()
        } else {
            caps.as_mut_ptr()
        },
        CapabilityCount: u32::try_from(caps.len()).map_err(io::Error::other)?,
        Reserved: 0,
    };
    let std = if launch.stdio {
        std_handles()?
    } else {
        [std::ptr::null_mut(); 3]
    };
    let mut inherit: Vec<HANDLE> = Vec::new();
    for h in std {
        if !h.is_null() && !inherit.contains(&h) {
            inherit.push(h);
        }
    }
    let mut attrs = Attributes::new(if inherit.is_empty() { 1 } else { 2 })?;
    // SAFETY: `security` and the SIDs and array it points to outlive CreateProcessW.
    unsafe {
        attrs.set(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
            (&raw const security).cast(),
            size_of::<SECURITY_CAPABILITIES>(),
        )?;
    }
    if !inherit.is_empty() {
        // Only the standard handles are inherited, never another handle this process
        // happens to hold.
        // SAFETY: `inherit` outlives CreateProcessW.
        unsafe {
            attrs.set(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inherit.as_ptr().cast(),
                size_of_val(inherit.as_slice()),
            )?;
        }
    }
    // SAFETY: STARTUPINFOEXW is plain data; all-zero is its empty value.
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = u32::try_from(size_of::<STARTUPINFOEXW>()).map_err(io::Error::other)?;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [
        si.StartupInfo.hStdInput,
        si.StartupInfo.hStdOutput,
        si.StartupInfo.hStdError,
    ] = std;
    si.lpAttributeList = attrs.list();
    // SAFETY: PROCESS_INFORMATION is plain data; all-zero is its empty value.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let program: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt as _;
        launch
            .program
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect()
    };
    let dir: Option<Vec<u16>> = launch.dir.map(|d| {
        use std::os::windows::ffi::OsStrExt as _;
        d.as_os_str().encode_wide().chain([0]).collect()
    });
    let mut command_line = launch.command_line.clone();
    let env = environment_block();
    // SAFETY: every pointer is valid for the call; the command line is a writable,
    // NUL-terminated copy; the environment block is double-NUL-terminated UTF-16; a
    // null directory means this process's own.
    let ok = unsafe {
        CreateProcessW(
            program.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            i32::from(!inherit.is_empty()),
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            dir.as_ref().map_or(std::ptr::null(), Vec::as_ptr),
            &raw const si.StartupInfo,
            &raw mut pi,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = Owned(pi.hProcess);
    drop(Owned(pi.hThread));
    // SAFETY: a valid process handle.
    if unsafe { WaitForSingleObject(process.0, INFINITE) } == WAIT_FAILED {
        return Err(io::Error::last_os_error());
    }
    let mut code = 0u32;
    // SAFETY: a valid process handle and out pointer.
    if unsafe { GetExitCodeProcess(process.0, &raw mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}
