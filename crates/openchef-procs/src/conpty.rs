//! A Windows pseudo console (`ConPTY`) for tests that drive a console program the way a
//! terminal does (R6.6): the program sees a real console; the test writes VT input and
//! reads the screen as VT output. `CreatePseudoConsole`, pipes, resize and close.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::PathBuf;

use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

use crate::Error;

/// What to start on a pseudo console.
#[derive(Debug, Clone)]
pub struct Spawn {
    /// The executable.
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<OsString>,
    /// Its working directory.
    pub dir: PathBuf,
    /// Variables set (`Some`) or removed (`None`) on top of this process's environment.
    pub env: Vec<(OsString, Option<OsString>)>,
    /// Columns of the console.
    pub cols: u16,
    /// Rows of the console.
    pub rows: u16,
}

/// A program running on its own pseudo console; it is killed and the console closed
/// on drop.
#[derive(Debug)]
pub struct PseudoConsole {
    hpc: HPCON,
    input: Option<File>,
    output: Option<File>,
    process: OwnedHandle,
}

fn failed(call: &'static str) -> Error {
    Error::Console {
        call,
        source: io::Error::last_os_error(),
    }
}

fn hresult(call: &'static str, hr: i32) -> Result<(), Error> {
    if hr < 0 {
        return Err(Error::Console {
            call,
            source: io::Error::from_raw_os_error(hr),
        });
    }
    Ok(())
}

/// A pipe: (read end, write end).
fn pipe() -> Result<(OwnedHandle, OwnedHandle), Error> {
    let mut read: HANDLE = std::ptr::null_mut();
    let mut write: HANDLE = std::ptr::null_mut();
    // SAFETY: both out pointers are valid; no security attributes, default size.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, std::ptr::null(), 0) } == 0 {
        return Err(failed("CreatePipe"));
    }
    // SAFETY: CreatePipe returned two fresh handles that nothing else owns.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

fn coord(cols: u16, rows: u16) -> COORD {
    COORD {
        X: i16::try_from(cols).unwrap_or(i16::MAX),
        Y: i16::try_from(rows).unwrap_or(i16::MAX),
    }
}

/// One argument quoted for `CommandLineToArgvW`.
fn quote(arg: &OsStr, out: &mut Vec<u16>) {
    let wide: Vec<u16> = arg.encode_wide().collect();
    let plain = !wide.is_empty()
        && !wide
            .iter()
            .any(|&c| c == u16::from(b' ') || c == u16::from(b'\t') || c == u16::from(b'"'));
    if plain {
        out.extend(wide);
        return;
    }
    out.push(u16::from(b'"'));
    let mut slashes = 0usize;
    for c in wide {
        if c == u16::from(b'\\') {
            slashes += 1;
            continue;
        }
        let doubled = if c == u16::from(b'"') {
            slashes * 2 + 1
        } else {
            slashes
        };
        out.extend(std::iter::repeat_n(u16::from(b'\\'), doubled));
        slashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes * 2));
    out.push(u16::from(b'"'));
}

/// This process's environment with `changes` applied, as a sorted `CreateProcessW`
/// block.
fn environment(changes: &[(OsString, Option<OsString>)]) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| {
            !changes
                .iter()
                .any(|(c, _)| c.eq_ignore_ascii_case(k.as_os_str()))
        })
        .collect();
    vars.extend(
        changes
            .iter()
            .filter_map(|(k, v)| v.as_ref().map(|v| (k.clone(), v.clone()))),
    );
    vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
    let mut out = Vec::new();
    for (k, v) in vars {
        out.extend(k.encode_wide());
        out.push(u16::from(b'='));
        out.extend(v.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

/// An initialized attribute list with one entry, deleted on drop.
struct Attributes {
    buf: Vec<u64>,
}

impl Attributes {
    fn one() -> Result<Self, Error> {
        let mut size = 0usize;
        // SAFETY: a size query with no list; it fails with ERROR_INSUFFICIENT_BUFFER by
        // design and only writes `size`.
        let _size_query =
            unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &raw mut size) };
        let mut buf = vec![0u64; size.div_ceil(8)];
        // SAFETY: `buf` is writable for at least `size` bytes.
        let ok = unsafe {
            InitializeProcThreadAttributeList(buf.as_mut_ptr().cast(), 1, 0, &raw mut size)
        };
        if ok == 0 {
            return Err(failed("InitializeProcThreadAttributeList"));
        }
        Ok(Self { buf })
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        let list = self.list();
        // SAFETY: initialized in `one`, deleted once.
        unsafe { DeleteProcThreadAttributeList(list) };
    }
}

/// Starts `spawn` attached to pseudo console `hpc`.
fn start(hpc: HPCON, spawn: &Spawn) -> Result<OwnedHandle, Error> {
    let mut attrs = Attributes::one()?;
    let list = attrs.list();
    // SAFETY: `list` was initialized; the pseudo console handle is passed by value,
    // as the attribute requires, and outlives CreateProcessW.
    let ok = unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            hpc as *const core::ffi::c_void,
            size_of::<HPCON>(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    if ok == 0 {
        return Err(failed("UpdateProcThreadAttribute"));
    }
    // SAFETY: STARTUPINFOEXW is plain data; all-zero is its empty value.
    let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    si.StartupInfo.cb = u32::try_from(size_of::<STARTUPINFOEXW>()).unwrap_or(u32::MAX);
    // Null standard handles: the program gets the pseudo console's, never this
    // process's (a test runner's pipes).
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.lpAttributeList = list;
    let mut line = Vec::new();
    quote(spawn.program.as_os_str(), &mut line);
    for arg in &spawn.args {
        line.push(u16::from(b' '));
        quote(arg, &mut line);
    }
    line.push(0);
    let dir: Vec<u16> = spawn.dir.as_os_str().encode_wide().chain([0]).collect();
    let env = environment(&spawn.env);
    // SAFETY: PROCESS_INFORMATION is plain data; all-zero is its empty value.
    let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the command line is a writable NUL-terminated copy, the directory is
    // NUL-terminated, the environment block double-NUL-terminated UTF-16, and the
    // attribute list stays alive for the call. No handle is inherited.
    let ok = unsafe {
        CreateProcessW(
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            dir.as_ptr(),
            &raw const si.StartupInfo,
            &raw mut pi,
        )
    };
    if ok == 0 {
        return Err(failed("CreateProcessW"));
    }
    // SAFETY: CreateProcessW returned two fresh handles that nothing else owns.
    let (process, thread) = unsafe {
        (
            OwnedHandle::from_raw_handle(pi.hProcess),
            OwnedHandle::from_raw_handle(pi.hThread),
        )
    };
    drop(thread);
    Ok(process)
}

impl PseudoConsole {
    /// Starts `spawn.program` on a new pseudo console of the given size.
    ///
    /// # Errors
    ///
    /// [`Error::Console`] when a pipe, the console or the process cannot be created.
    pub fn spawn(spawn: &Spawn) -> Result<Self, Error> {
        let (console_in, input) = pipe()?;
        let (output, console_out) = pipe()?;
        let mut hpc: HPCON = 0;
        // SAFETY: both handles are valid pipe ends; `hpc` is a valid out pointer.
        let hr = unsafe {
            CreatePseudoConsole(
                coord(spawn.cols, spawn.rows),
                console_in.as_raw_handle(),
                console_out.as_raw_handle(),
                0,
                &raw mut hpc,
            )
        };
        hresult("CreatePseudoConsole", hr)?;
        // The console holds its own duplicates of its ends.
        drop((console_in, console_out));
        let process = match start(hpc, spawn) {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: the pseudo console created above, closed once.
                unsafe { ClosePseudoConsole(hpc) };
                return Err(e);
            }
        };
        Ok(Self {
            hpc,
            input: Some(File::from(input)),
            output: Some(File::from(output)),
            process,
        })
    }
    /// The write end of the console's input: VT sequences as a terminal sends them.
    /// `None` once taken.
    pub fn take_input(&mut self) -> Option<File> {
        self.input.take()
    }

    /// The read end of the console's output: the screen as VT sequences. Read it on a
    /// thread of its own until EOF; the console blocks when nobody reads. `None` once
    /// taken.
    pub fn take_output(&mut self) -> Option<File> {
        self.output.take()
    }

    /// Resizes the console, as a terminal window does.
    ///
    /// # Errors
    ///
    /// [`Error::Console`] when the console refuses.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), Error> {
        // SAFETY: `hpc` is the open pseudo console of this value.
        let hr = unsafe { ResizePseudoConsole(self.hpc, coord(cols, rows)) };
        hresult("ResizePseudoConsole", hr)
    }

    /// The program's exit code once it has exited.
    ///
    /// # Errors
    ///
    /// [`Error::Console`] when the process cannot be queried.
    pub fn try_wait(&self) -> Result<Option<u32>, Error> {
        let process = self.process.as_raw_handle();
        // SAFETY: a valid process handle owned by this value; a zero timeout only polls.
        if unsafe { WaitForSingleObject(process, 0) } != WAIT_OBJECT_0 {
            return Ok(None);
        }
        let mut code = 0u32;
        // SAFETY: a valid process handle and out pointer.
        if unsafe { GetExitCodeProcess(process, &raw mut code) } == 0 {
            return Err(failed("GetExitCodeProcess"));
        }
        Ok(Some(code))
    }
}

impl Drop for PseudoConsole {
    fn drop(&mut self) {
        // SAFETY: a valid process handle owned by this value; failing means it has
        // already exited.
        let _ended = unsafe { TerminateProcess(self.process.as_raw_handle(), 1) };
        // Closing our ends first keeps ClosePseudoConsole from waiting on a reader.
        drop(self.input.take());
        drop(self.output.take());
        // SAFETY: `hpc` is the open pseudo console of this value, closed once.
        unsafe { ClosePseudoConsole(self.hpc) };
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, reason = "tests")]

    use std::io::Read as _;

    use super::{PseudoConsole, Spawn, quote};

    #[test]
    fn arguments_are_quoted_for_command_line_to_argv() {
        let q = |s: &str| {
            let mut out = Vec::new();
            quote(std::ffi::OsStr::new(s), &mut out);
            String::from_utf16(&out).unwrap()
        };
        assert_eq!(q("plain"), "plain");
        assert_eq!(q("C:\\Program Files\\x"), "\"C:\\Program Files\\x\"");
        assert_eq!(q("a\"b"), "\"a\\\"b\"");
        assert_eq!(q("end\\ "), "\"end\\ \"");
        assert_eq!(q("trail\\"), "trail\\");
        assert_eq!(q("sp ace\\"), "\"sp ace\\\\\"");
        assert_eq!(q(""), "\"\"");
    }

    /// A program on the pseudo console writes to it and exits; the output arrives as VT.
    #[test]
    fn a_program_writes_to_the_console() {
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut console = PseudoConsole::spawn(&Spawn {
            program: comspec.into(),
            args: vec!["/D".into(), "/C".into(), "echo conpty-ok".into()],
            dir: std::env::temp_dir(),
            env: Vec::new(),
            cols: 80,
            rows: 25,
        })
        .unwrap();
        let mut output = console.take_output().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        drop(std::thread::spawn(move || {
            let mut seen = Vec::new();
            let mut buf = [0_u8; 1024];
            while let Ok(n) = output.read(&mut buf) {
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
                if String::from_utf8_lossy(&seen).contains("conpty-ok") {
                    // The test may have stopped waiting; then nobody needs the signal.
                    let _sent = tx.send(());
                }
            }
        }));
        rx.recv_timeout(std::time::Duration::from_secs(20))
            .expect("the output reaches the reader");
        console.resize(100, 30).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while console.try_wait().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "cmd never exited");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(console.try_wait().unwrap(), Some(0));
    }
}
