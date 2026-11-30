//! Owner-only access to a file or directory: mode `0600`/`0700` on Unix, a protected
//! DACL with a single ACE for the current user on Windows.
//!
//! On Windows the ACL of the object itself is what counts: a directory ACL does not
//! protect what is inside it, because traverse checking is bypassed for every user
//! (S3, `docs/research/s3-windows.md` Part C). [`restrict_dir_to_owner`] therefore
//! gives a directory inheritable ACEs, so that a file created in it is born owner-only.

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

/// Restricts the directory `dir` so that what is created in it from now on is born
/// accessible only to the current user: mode `0700` on Unix; on Windows a protected
/// DACL whose only ACEs, full control for the user and SYSTEM, are inherited by new
/// files and subdirectories.
///
/// Existing children keep their ACLs: on Windows the DACL is set without propagation,
/// so a large tree (worktrees) is not rewritten on every call.
///
/// # Errors
///
/// [`Error::Policy`] when `dir` is not a directory or the permissions cannot be set.
pub fn restrict_dir_to_owner(dir: &Path) -> Result<(), Error> {
    platform_dir(dir).map_err(|e| Error::Policy(format!("restrict {}: {e}", dir.display())))
}

#[cfg(unix)]
fn platform(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = if path.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
fn platform_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    ensure_dir(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(windows)]
fn platform(path: &Path) -> std::io::Result<()> {
    windows::restrict(path)
}

#[cfg(windows)]
fn platform_dir(dir: &Path) -> std::io::Result<()> {
    ensure_dir(dir)?;
    windows::restrict_dir(dir)
}

#[cfg(not(any(unix, windows)))]
fn platform(_path: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[cfg(not(any(unix, windows)))]
fn platform_dir(_dir: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

#[cfg(any(unix, windows))]
fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    if std::fs::metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(std::io::Error::from(std::io::ErrorKind::NotADirectory))
    }
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::Authorization::{SE_FILE_OBJECT, SetNamedSecurityInfoW};
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_FLAGS, ACL, ACL_REVISION, AddAccessAllowedAceEx,
        CONTAINER_INHERIT_ACE, CreateWellKnownSid, DACL_SECURITY_INFORMATION, GetLengthSid,
        GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, OBJECT_INHERIT_ACE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SE_DACL_PROTECTED, SECURITY_DESCRIPTOR,
        SECURITY_MAX_SID_SIZE, SetFileSecurityW, SetSecurityDescriptorControl,
        SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::SystemServices::SECURITY_DESCRIPTOR_REVISION;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Room for any SID (`SECURITY_MAX_SID_SIZE` bytes), in 8-byte words.
    const SID_WORDS: usize = 9;
    const _: () = assert!(SECURITY_MAX_SID_SIZE as usize <= SID_WORDS * 8);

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

    /// The user's SID inside a [`token_user`] buffer; valid while `user` lives.
    fn user_sid(user: &[u64]) -> PSID {
        // SAFETY: `token_user` filled the buffer with a TOKEN_USER; its SID pointer
        // points into the same buffer.
        unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    /// The SID of `NT AUTHORITY\SYSTEM`.
    fn system_sid() -> io::Result<[u64; SID_WORDS]> {
        let mut buf = [0u64; SID_WORDS];
        let mut len = SECURITY_MAX_SID_SIZE;
        // SAFETY: `buf` is writable for `len` bytes; a local well-known SID needs no
        // domain SID.
        let ok = unsafe {
            CreateWellKnownSid(
                WinLocalSystemSid,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &raw mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(buf)
    }

    /// An ACL granting full control to each SID, every ACE with `flags`, in an
    /// 8-byte aligned buffer.
    fn full_control_acl(sids: &[PSID], flags: ACE_FLAGS) -> io::Result<Vec<u64>> {
        let mut size = std::mem::size_of::<ACL>();
        for &sid in sids {
            // SAFETY: the caller passes valid SIDs whose buffers outlive this call.
            let sid_len = unsafe { GetLengthSid(sid) };
            // One ACCESS_ALLOWED_ACE whose SidStart is replaced by the SID.
            size += std::mem::size_of::<ACCESS_ALLOWED_ACE>() - std::mem::size_of::<u32>()
                + usize::try_from(sid_len).map_err(io::Error::other)?;
        }
        let mut buf = vec![0u64; size.div_ceil(8)];
        let acl: *mut ACL = buf.as_mut_ptr().cast();
        let acl_len = u32::try_from(buf.len() * 8).map_err(io::Error::other)?;
        // SAFETY: `acl` points to `acl_len` writable, aligned bytes.
        if unsafe { InitializeAcl(acl, acl_len, ACL_REVISION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        for &sid in sids {
            // SAFETY: `acl` was initialized above with room for every ACE; `sid` is
            // valid.
            let added =
                unsafe { AddAccessAllowedAceEx(acl, ACL_REVISION, flags, FILE_ALL_ACCESS, sid) };
            if added == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(buf)
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    pub(super) fn restrict(path: &Path) -> io::Result<()> {
        let user = token_user()?;
        let mut acl = full_control_acl(&[user_sid(&user)], 0)?;
        let wide = wide(path);
        // SAFETY: `wide` is NUL-terminated; `acl` is a valid ACL; the owner, group and
        // SACL are not changed (null).
        let rc = unsafe {
            SetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl.as_mut_ptr().cast(),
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

    /// Uses `SetFileSecurityW` because, unlike `SetNamedSecurityInfoW`, it does not
    /// propagate the new inheritable ACEs to existing children; only objects created
    /// afterwards inherit them.
    pub(super) fn restrict_dir(dir: &Path) -> io::Result<()> {
        let user = token_user()?;
        let system = system_sid()?;
        let sids = [user_sid(&user), system.as_ptr().cast_mut().cast()];
        let acl = full_control_acl(&sids, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE)?;
        let mut sd = std::mem::MaybeUninit::<SECURITY_DESCRIPTOR>::zeroed();
        let sd_ptr = sd.as_mut_ptr().cast();
        // SAFETY: `sd_ptr` points to a writable SECURITY_DESCRIPTOR.
        if unsafe { InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `sd_ptr` was initialized above; the absolute descriptor only points to
        // `acl`, which outlives every use of the descriptor in this function.
        if unsafe { SetSecurityDescriptorDacl(sd_ptr, 1, acl.as_ptr().cast(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `sd_ptr` is an initialized descriptor.
        let protected =
            unsafe { SetSecurityDescriptorControl(sd_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED) };
        if protected == 0 {
            return Err(io::Error::last_os_error());
        }
        let wide = wide(dir);
        // SAFETY: `wide` is NUL-terminated; `sd_ptr` is a valid descriptor and only its
        // DACL is written.
        if unsafe { SetFileSecurityW(wide.as_ptr(), DACL_SECURITY_INFORMATION, sd_ptr) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{restrict_dir_to_owner, restrict_to_owner};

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

    #[cfg(unix)]
    #[test]
    fn unix_dir_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        restrict_dir_to_owner(dir.path()).unwrap();
        let mode = std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    /// The ACE lines `icacls` prints for `path` (the first carries the path itself).
    #[cfg(windows)]
    fn icacls(path: &std::path::Path) -> Vec<String> {
        let out = std::process::Command::new("icacls")
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .take_while(|l| !l.trim().is_empty())
            .map(str::to_owned)
            .collect()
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
        let aces = icacls(&file);
        assert_eq!(aces.len(), 1, "one ACE expected: {aces:?}");
        assert!(
            aces[0].ends_with(":(F)"),
            "full control, not inherited: {aces:?}"
        );
    }

    /// The directory's DACL is protected (no inherited ACEs) and holds two inheritable
    /// full-control ACEs, the user's and SYSTEM's; a file created in it afterwards is
    /// born with exactly those two, inherited.
    #[cfg(windows)]
    #[test]
    fn windows_dir_is_protected_and_inheritable() {
        let dir = tempfile::tempdir().unwrap();
        restrict_dir_to_owner(dir.path()).unwrap();
        let aces = icacls(dir.path());
        assert_eq!(aces.len(), 2, "two ACEs expected: {aces:?}");
        for ace in &aces {
            assert!(
                ace.ends_with(":(OI)(CI)(F)"),
                "inheritable, not inherited: {aces:?}"
            );
        }
        assert!(
            aces.iter().any(|a| a.contains("NT AUTHORITY\\SYSTEM")),
            "SYSTEM expected: {aces:?}"
        );
        let file = dir.path().join("born");
        std::fs::write(&file, "x").unwrap();
        // Whether icacls marks the ACEs `(I)` depends on the auto-inherit bit, which
        // `SetFileSecurityW` does not set; what matters is that the file is born with
        // exactly the user's and SYSTEM's full control, and nothing else.
        let born = icacls(&file);
        assert_eq!(born.len(), 2, "two ACEs expected: {born:?}");
        for ace in &born {
            assert!(
                ace.ends_with(":(F)") || ace.ends_with(":(I)(F)"),
                "full control: {born:?}"
            );
        }
        assert!(
            born.iter().any(|a| a.contains("NT AUTHORITY\\SYSTEM")),
            "SYSTEM expected: {born:?}"
        );
    }

    #[test]
    fn missing_path_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(restrict_to_owner(&dir.path().join("missing")).is_err());
        assert!(restrict_dir_to_owner(&dir.path().join("missing")).is_err());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn file_is_not_a_dir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, "x").unwrap();
        assert!(restrict_dir_to_owner(&file).is_err());
    }
}
