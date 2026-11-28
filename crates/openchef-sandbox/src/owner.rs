//! Owner-only access to a file or directory: mode `0600`/`0700` on Unix, a protected
//! DACL with a single ACE for the current user on Windows.
//!
//! On Windows the ACL of the object itself is what counts: a directory ACL does not
//! protect what is inside it, because traverse checking is bypassed for every user
//! (S3, `docs/research/s3-windows.md` Part C).

use std::path::Path;

use crate::Error;

/// Restricts `path` to the current user.
///
/// # Errors
///
/// [`Error::Policy`] when the permissions cannot be set.
pub fn restrict_to_owner(path: &Path) -> Result<(), Error> {
    platform(path).map_err(|e| Error::Policy(format!("restrict {}: {e}", path.display())))
}

#[cfg(unix)]
fn platform(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
fn platform(path: &Path) -> std::io::Result<()> {
    windows::restrict(path)
}

#[cfg(not(any(unix, windows)))]
fn platform(_path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, DACL_SECURITY_INFORMATION,
        GetLengthSid, GetTokenInformation, InitializeAcl, PROTECTED_DACL_SECURITY_INFORMATION,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// The current process token, closed on drop.
    struct Token(HANDLE);

    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this value and closed exactly once, here.
            let _closed = unsafe { CloseHandle(self.0) };
        }
    }

    /// The `TOKEN_USER` of this process, in an 8-byte aligned buffer that also holds
    /// the SID it points to.
    fn token_user() -> io::Result<Vec<u64>> {
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo-handle of this process is always valid; `handle` is a
        // valid out pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Token(handle);
        let mut len = 0u32;
        // SAFETY: a size query: no buffer, `len` receives the required size. The call
        // fails with ERROR_INSUFFICIENT_BUFFER by design.
        let _size_query = unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &raw mut len)
        };
        let words = usize::try_from(len).map_err(io::Error::other)?.div_ceil(8);
        let mut buf = vec![0u64; words];
        // SAFETY: `buf` is writable for at least `len` bytes and 8-byte aligned, which
        // satisfies TOKEN_USER's alignment.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr().cast(),
                len,
                &raw mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    pub(super) fn restrict(path: &Path) -> io::Result<()> {
        let user = token_user()?;
        // SAFETY: `token_user` filled the buffer with a TOKEN_USER; its SID pointer
        // points into the same buffer, which lives until the end of this function.
        let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        // SAFETY: `sid` is a valid SID (see above).
        let sid_len = unsafe { GetLengthSid(sid) };
        // ACL header + one ACCESS_ALLOWED_ACE whose SidStart is replaced by the SID.
        let size = std::mem::size_of::<ACL>() + std::mem::size_of::<ACCESS_ALLOWED_ACE>()
            - std::mem::size_of::<u32>()
            + usize::try_from(sid_len).map_err(io::Error::other)?;
        let mut acl_buf = vec![0u64; size.div_ceil(8)];
        let acl: *mut ACL = acl_buf.as_mut_ptr().cast();
        let acl_len = u32::try_from(acl_buf.len() * 8).map_err(io::Error::other)?;
        // SAFETY: `acl` points to `acl_len` writable, aligned bytes.
        if unsafe { InitializeAcl(acl, acl_len, ACL_REVISION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `acl` was initialized above with room for this ACE; `sid` is valid.
        if unsafe { AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS, sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is NUL-terminated; `acl` is a valid ACL; the owner, group and
        // SACL are not changed (null).
        let rc = unsafe {
            SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null(),
            )
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(
                i32::try_from(rc).unwrap_or(i32::MAX),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::restrict_to_owner;

    #[cfg(unix)]
    #[test]
    fn unix_modes() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "x").unwrap();
        restrict_to_owner(&file).unwrap();
        restrict_to_owner(dir.path()).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&file), mode(dir.path())), (0o600, 0o700));
    }

    /// The DACL is protected and holds exactly one ACE, for the current user, and the
    /// owner can still read and write.
    #[cfg(windows)]
    #[test]
    fn windows_single_owner_ace() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "x").unwrap();
        restrict_to_owner(&file).unwrap();
        std::fs::write(&file, "y").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "y");
        let out = std::process::Command::new("icacls")
            .arg(&file)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let aces: Vec<&str> = text.lines().take_while(|l| !l.trim().is_empty()).collect();
        assert_eq!(aces.len(), 1, "one ACE expected: {text}");
        assert!(
            aces[0].ends_with(":(F)"),
            "full control, not inherited: {text}"
        );
    }

    #[test]
    fn missing_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(restrict_to_owner(&dir.path().join("missing")).is_err());
    }
}
