//! Part C: an AF_UNIX socket for the daemon API, its ACL, and stale socket files.
//!
//! Raw Winsock (`windows-sys`), because neither std nor tokio offers AF_UNIX on Windows.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
use windows_sys::Win32::Networking::WinSock::{
    AF_UNIX, INVALID_SOCKET, SOCK_STREAM, SOCKADDR, SOCKADDR_UN, SOCKET, WSADATA,
    WSAGetLastError, WSAStartup, accept, bind, closesocket, connect, listen, recv, send, socket,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};

use crate::token;

pub fn startup() {
    // SAFETY: zeroed WSADATA is a valid out buffer.
    let mut data: WSADATA = unsafe { std::mem::zeroed() };
    // SAFETY: valid out pointer.
    let rc = unsafe { WSAStartup(0x0202, &raw mut data) };
    assert_eq!(rc, 0, "WSAStartup failed: {rc}");
}

/// A Winsock error code, e.g. 10061 (`WSAECONNREFUSED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WsaError(pub i32);

impl std::fmt::Display for WsaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self.0 {
            10013 => "WSAEACCES",
            10022 => "WSAEINVAL",
            10048 => "WSAEADDRINUSE",
            10049 => "WSAEADDRNOTAVAIL",
            10050 => "WSAENETDOWN",
            10061 => "WSAECONNREFUSED",
            10047 => "WSAEAFNOSUPPORT",
            _ => "?",
        };
        write!(f, "{} ({name}): {}", self.0, io::Error::from_raw_os_error(self.0))
    }
}

fn last() -> WsaError {
    // SAFETY: no arguments.
    WsaError(unsafe { WSAGetLastError() })
}

fn addr(path: &Path) -> SOCKADDR_UN {
    // SAFETY: zeroed is a valid SOCKADDR_UN.
    let mut a: SOCKADDR_UN = unsafe { std::mem::zeroed() };
    a.sun_family = AF_UNIX;
    // AF_UNIX on Windows takes a UTF-8 path in a 108-byte buffer.
    let bytes = path.to_string_lossy().into_owned().into_bytes();
    assert!(bytes.len() < a.sun_path.len(), "socket path longer than 107 bytes");
    for (d, s) in a.sun_path.iter_mut().zip(bytes) {
        *d = s as _;
    }
    a
}

pub struct Sock(pub SOCKET);

impl Drop for Sock {
    fn drop(&mut self) {
        // SAFETY: owned socket.
        unsafe { closesocket(self.0) };
    }
}

fn new_socket() -> Result<Sock, WsaError> {
    // SAFETY: plain call.
    let s = unsafe { socket(i32::from(AF_UNIX), SOCK_STREAM, 0) };
    if s == INVALID_SOCKET { Err(last()) } else { Ok(Sock(s)) }
}

pub fn bind_listen(path: &Path) -> Result<Sock, WsaError> {
    let s = new_socket()?;
    let a = addr(path);
    // SAFETY: `a` is a valid SOCKADDR_UN of the size passed.
    if unsafe { bind(s.0, (&raw const a).cast::<SOCKADDR>(), size_of_val(&a) as i32) } != 0 {
        return Err(last());
    }
    // SAFETY: bound socket.
    if unsafe { listen(s.0, 16) } != 0 {
        return Err(last());
    }
    Ok(s)
}

pub fn dial(path: &Path) -> Result<Sock, WsaError> {
    let s = new_socket()?;
    let a = addr(path);
    // SAFETY: as in `bind_listen`.
    if unsafe { connect(s.0, (&raw const a).cast::<SOCKADDR>(), size_of_val(&a) as i32) } != 0 {
        return Err(last());
    }
    Ok(s)
}

fn accept_one(l: &Sock) -> Result<Sock, WsaError> {
    // SAFETY: null address out-params are allowed.
    let s = unsafe { accept(l.0, std::ptr::null_mut(), std::ptr::null_mut()) };
    if s == INVALID_SOCKET { Err(last()) } else { Ok(Sock(s)) }
}

fn send_all(s: &Sock, data: &[u8]) -> Result<(), WsaError> {
    let mut off = 0;
    while off < data.len() {
        let chunk = &data[off..];
        // SAFETY: `chunk` is readable for its length.
        let n = unsafe { send(s.0, chunk.as_ptr(), chunk.len() as i32, 0) };
        if n <= 0 {
            return Err(last());
        }
        off += n as usize;
    }
    Ok(())
}

/// Reads up to and including the next `\n`.
fn read_line(s: &Sock) -> Result<String, WsaError> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        // SAFETY: `b` is writable for one byte.
        let n = unsafe { recv(s.0, b.as_mut_ptr(), 1, 0) };
        if n <= 0 {
            return if n == 0 { Ok(String::from_utf8_lossy(&out).into()) } else { Err(last()) };
        }
        out.push(b[0]);
        if b[0] == b'\n' {
            return Ok(String::from_utf8_lossy(&out).into());
        }
    }
}

/// Applies a protected DACL given in SDDL (e.g. `D:P(A;;FA;;;<sid>)`) to `path`.
pub fn set_dacl(path: &Path, sddl: &str) -> io::Result<()> {
    let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: valid NUL-terminated string and out pointer.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `sd` came from the call above.
    let ok = unsafe { GetSecurityDescriptorDacl(sd, &raw mut present, &raw mut dacl, &raw mut defaulted) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let p: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // SAFETY: valid path, DACL from a live descriptor.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            p.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    // SAFETY: allocated by ConvertStringSecurityDescriptor…
    unsafe { LocalFree(sd as HLOCAL) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}

fn icacls(path: &Path) -> String {
    let out = Command::new("icacls").arg(path).output().map(|o| o.stdout).unwrap_or_default();
    String::from_utf8_lossy(&out).lines().take_while(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("\n")
}

fn dir() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let d = home.join(".openchef-spike");
    std::fs::create_dir_all(&d).expect("mkdir");
    d
}

fn row(name: &str, expected: &str, actual: &str) {
    let verdict = if actual.starts_with(expected) { "PASS" } else { "UNEXPECTED" };
    println!("| {name} | {expected} | {actual} | {verdict} |");
}

fn outcome<T>(r: Result<T, WsaError>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(e) => format!("fail {e}"),
    }
}

/// Echo server: one connection, sends a notification first, then answers each line.
fn serve_echo(l: Sock) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while let Ok(c) = accept_one(&l) {
            let _ = send_all(&c, b"{\"jsonrpc\":\"2.0\",\"method\":\"hello\"}\n");
            while let Ok(line) = read_line(&c) {
                if line.is_empty() {
                    break;
                }
                let reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}}\n", line.trim().len());
                if send_all(&c, reply.as_bytes()).is_err() {
                    break;
                }
            }
        }
    })
}

fn round_trip(path: &Path) -> Result<(String, String, Duration), WsaError> {
    let c = dial(path)?;
    let hello = read_line(&c)?;
    let t0 = Instant::now();
    send_all(&c, b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")?;
    let reply = read_line(&c)?;
    Ok((hello.trim().into(), reply.trim().into(), t0.elapsed()))
}

pub fn run(what: &str, rest: &[String]) {
    startup();
    match what {
        "basic" => basic(),
        "acl" => acl(),
        "stale" => stale(),
        // Internal: binds and exits without cleanup (simulated crash).
        "stale-inner" => {
            let l = bind_listen(Path::new(&rest[0])).expect("bind");
            println!("bound; exiting without closing or unlinking");
            std::mem::forget(l);
            std::process::exit(3);
        }
        // Internal: one client connection, for runs under another token (Part D).
        "connect" => println!("connect {}: {}", rest[0], outcome(round_trip(Path::new(&rest[0])))),
        // Serve until killed, for a connect from another account or token.
        "serve" => {
            let p = PathBuf::from(&rest[0]);
            let _ = std::fs::remove_file(&p);
            let l = bind_listen(&p).expect("bind");
            match rest.get(1).map(String::as_str) {
                Some("--user-only") => {
                    let sid = token::user_sid();
                    set_dacl(&p, &format!("D:P(A;;FA;;;{sid})")).expect("dacl");
                }
                // The control for C.9: anyone may connect.
                Some("--everyone") => set_dacl(&p, "D:P(A;;FA;;;WD)").expect("dacl"),
                _ => {}
            }
            println!("serving {} (Ctrl-C to stop)\n{}", p.display(), icacls(&p));
            serve_echo(l).join().ok();
        }
        other => panic!("unknown socket experiment {other}"),
    }
}

fn basic() {
    let path = dir().join("daemon.sock");
    let _ = std::fs::remove_file(&path);
    println!("path: {} ({} bytes)", path.display(), path.to_string_lossy().len());
    row("connect, no socket file", "fail", &outcome(dial(&path)));
    let l = bind_listen(&path).expect("bind");
    let meta = std::fs::symlink_metadata(&path);
    println!(
        "socket file after bind: exists={} attrs={:?}",
        path.exists(),
        meta.as_ref().map(|m| {
            use std::os::windows::fs::MetadataExt as _;
            format!("{:#x}", m.file_attributes())
        })
    );
    println!("default ACL (inherited):\n{}", icacls(&path));
    let _server = serve_echo(l);
    match round_trip(&path) {
        Ok((hello, reply, rtt)) => {
            row("server → client notification", "ok", &format!("ok {hello}"));
            row("client → server request, reply", "ok", &format!("ok {reply} in {rtt:?}"));
        }
        Err(e) => row("round trip", "ok", &format!("fail {e}")),
    }
    let t0 = Instant::now();
    let mut ok = 0;
    for _ in 0..200 {
        if round_trip(&path).is_ok() {
            ok += 1;
        }
    }
    row("200 sequential connections", "ok", &format!("ok {ok}/200 in {:?}", t0.elapsed()));
    let long = dir().join("x".repeat(120));
    println!("path limit: {} bytes would not fit sun_path (108)", long.to_string_lossy().len());
}

fn acl() {
    let d = dir().join("acl");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("mkdir");
    let path = d.join("daemon.sock");
    let sid = token::user_sid();
    println!("current user SID: {sid}");
    let l = bind_listen(&path).expect("bind");
    let _server = serve_echo(l);

    set_dacl(&path, &format!("D:P(A;;FA;;;{sid})")).expect("dacl user-only");
    println!("socket ACL user-only:\n{}", icacls(&path));
    row("connect, socket ACL = only me", "ok", &outcome(round_trip(&path)));

    set_dacl(&path, "D:P(A;;FA;;;SY)").expect("dacl system-only");
    println!("socket ACL SYSTEM-only:\n{}", icacls(&path));
    row("connect, socket ACL excludes me", "fail", &outcome(round_trip(&path)));

    set_dacl(&path, &format!("D:P(A;;FR;;;{sid})")).expect("dacl read-only");
    row("connect, socket ACL = me, read only", "fail", &outcome(round_trip(&path)));

    // Directory ACL alone: socket open to me, directory closed to me.
    set_dacl(&path, &format!("D:P(A;;FA;;;{sid})")).expect("dacl user-only");
    set_dacl(&d, "D:P(A;OICI;FA;;;SY)").expect("dir dacl");
    row("connect, dir ACL excludes me, socket ACL allows", "?", &outcome(round_trip(&path)));
    // Restore so the directory can be removed.
    let _ = set_dacl(&d, &format!("D:P(A;OICI;FA;;;{sid})"));

    // Socket born in a user-only directory inherits the restriction (no window).
    let d2 = dir().join("acl-inherit");
    let _ = std::fs::remove_dir_all(&d2);
    std::fs::create_dir_all(&d2).expect("mkdir");
    set_dacl(&d2, &format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)")).expect("dir dacl");
    let p2 = d2.join("daemon.sock");
    let l2 = bind_listen(&p2).expect("bind inherit");
    println!("socket bound in a user-only dir inherits:\n{}", icacls(&p2));
    let _s2 = serve_echo(l2);
    row("connect, inherited user-only ACL", "ok", &outcome(round_trip(&p2)));
}

fn stale() {
    let path = dir().join("stale.sock");
    let _ = std::fs::remove_file(&path);
    let me = std::env::current_exe().expect("exe");
    let st = Command::new(me).args(["socket", "stale-inner"]).arg(&path).status().expect("inner");
    println!("inner exited with {st}");
    row("socket file left after crash", "true", &path.exists().to_string());
    row("connect to stale socket", "fail", &outcome(dial(&path)));
    row("bind over stale file", "fail", &outcome(bind_listen(&path)));
    row("remove stale file", "ok", &match std::fs::remove_file(&path) {
        Ok(()) => "ok".to_owned(),
        Err(e) => format!("fail {e}"),
    });
    let l = bind_listen(&path);
    row("bind after removal", "ok", &outcome(l.as_ref().map(|_| ()).map_err(|e| *e)));
    if let Ok(l) = l {
        let _s = serve_echo(l);
        row("round trip after re-bind", "ok", &outcome(round_trip(&path)));
    }
    // A live listener: removing its file while it runs.
    let p3 = dir().join("live.sock");
    let _ = std::fs::remove_file(&p3);
    let l3 = bind_listen(&p3).expect("bind live");
    let _s3 = serve_echo(l3);
    row("remove the file of a live listener", "?", &match std::fs::remove_file(&p3) {
        Ok(()) => "ok (deleted)".to_owned(),
        Err(e) => format!("fail {e}"),
    });
    row("connect after that removal", "?", &outcome(round_trip(&p3)));
}
