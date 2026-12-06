//! SIDs, copied into buffers this crate owns so no Windows allocation outlives the call
//! that made it.

use std::io;
use std::os::windows::ffi::OsStrExt as _;

use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    CopySid, CreateWellKnownSid, DeriveCapabilitySidsFromName, FreeSid, GetLengthSid, PSID,
    SECURITY_MAX_SID_SIZE, WELL_KNOWN_SID_TYPE,
};

/// An owned SID in an 8-byte aligned buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sid(Vec<u64>);

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
}

impl Sid {
    /// A copy of the SID at `p`.
    ///
    /// # Safety
    ///
    /// `p` must point to a valid SID.
    unsafe fn copy(p: PSID) -> io::Result<Self> {
        // SAFETY: the caller guarantees `p` is a valid SID.
        let len = unsafe { GetLengthSid(p) };
        let mut buf = vec![0u64; usize::try_from(len).map_err(io::Error::other)?.div_ceil(8)];
        // SAFETY: `buf` is writable for at least `len` bytes; `p` is valid.
        if unsafe { CopySid(len, buf.as_mut_ptr().cast(), p) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buf))
    }

    /// The pointer the Windows APIs take; valid while `self` lives.
    pub(crate) fn as_psid(&self) -> PSID {
        self.0.as_ptr().cast_mut().cast()
    }

    /// The `AppContainer` `name`, its profile created on first use: `CreateProcessW`
    /// fails with `ERROR_FILE_NOT_FOUND` for a container without one.
    pub(crate) fn app_container_profile(name: &str) -> io::Result<Self> {
        /// `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`.
        const ALREADY_EXISTS: i32 = i32::from_ne_bytes(0x8007_00B7_u32.to_ne_bytes());
        let wide_name = wide(name);
        let mut p: PSID = std::ptr::null_mut();
        // SAFETY: the strings are NUL-terminated; no capabilities; `p` is a valid out
        // pointer.
        let hr = unsafe {
            CreateAppContainerProfile(
                wide_name.as_ptr(),
                wide_name.as_ptr(),
                wide_name.as_ptr(),
                std::ptr::null(),
                0,
                &raw mut p,
            )
        };
        match hr {
            0 => {
                // SAFETY: the call succeeded, so `p` is a valid SID.
                let sid = unsafe { Self::copy(p) };
                // SAFETY: allocated by the call above, freed once.
                let _freed = unsafe { FreeSid(p) };
                sid
            }
            ALREADY_EXISTS => Self::app_container(name),
            other => Err(io::Error::other(format!(
                "CreateAppContainerProfile: {other:#x}"
            ))),
        }
    }

    /// The `AppContainer` SID for `name`, derived without touching its profile.
    pub(crate) fn app_container(name: &str) -> io::Result<Self> {
        let mut p: PSID = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated; `p` is a valid out pointer.
        let hr =
            unsafe { DeriveAppContainerSidFromAppContainerName(wide(name).as_ptr(), &raw mut p) };
        if hr != 0 {
            return Err(io::Error::other(format!(
                "DeriveAppContainerSidFromAppContainerName: {hr:#x}"
            )));
        }
        // SAFETY: the call succeeded, so `p` is a valid SID.
        let sid = unsafe { Self::copy(p) };
        // SAFETY: allocated by the call above, freed once with the matching function.
        let _freed = unsafe { FreeSid(p) };
        sid
    }

    /// The capability SID for `name`, as an app manifest's custom capability would get.
    pub(crate) fn capability(name: &str) -> io::Result<Self> {
        let mut groups: *mut PSID = std::ptr::null_mut();
        let mut n_groups = 0u32;
        let mut caps: *mut PSID = std::ptr::null_mut();
        let mut n_caps = 0u32;
        // SAFETY: `name` is NUL-terminated; every out pointer is valid.
        let ok = unsafe {
            DeriveCapabilitySidsFromName(
                wide(name).as_ptr(),
                &raw mut groups,
                &raw mut n_groups,
                &raw mut caps,
                &raw mut n_caps,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let first = if n_caps > 0 && !caps.is_null() {
            // SAFETY: `caps` holds `n_caps` valid SIDs.
            unsafe { Self::copy(*caps) }
        } else {
            Err(io::Error::other(format!("no capability SID for {name}")))
        };
        // SAFETY: the arrays and every SID in them were allocated with LocalAlloc by the
        // call above; each is freed exactly once.
        unsafe {
            for (arr, n) in [(groups, n_groups), (caps, n_caps)] {
                if arr.is_null() {
                    continue;
                }
                for i in 0..usize::try_from(n).unwrap_or(0) {
                    let _freed = LocalFree(*arr.add(i) as HLOCAL);
                }
                let _freed = LocalFree(arr as HLOCAL);
            }
        }
        first
    }

    /// The SID written as `text` (`S-1-…`).
    pub(crate) fn parse(text: &str) -> io::Result<Self> {
        let mut p: PSID = std::ptr::null_mut();
        // SAFETY: `text` is NUL-terminated; `p` is a valid out pointer.
        if unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &raw mut p) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the call succeeded, so `p` is a valid SID.
        let sid = unsafe { Self::copy(p) };
        // SAFETY: allocated with LocalAlloc by the call above, freed once.
        let _freed = unsafe { LocalFree(p as HLOCAL) };
        sid
    }

    /// A well-known SID (`internetClient`, `ALL APPLICATION PACKAGES`).
    pub(crate) fn well_known(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Self> {
        let mut buf = vec![0u64; (SECURITY_MAX_SID_SIZE as usize).div_ceil(8)];
        let mut len = SECURITY_MAX_SID_SIZE;
        // SAFETY: `buf` is writable for `len` bytes; these SIDs need no domain.
        let ok = unsafe {
            CreateWellKnownSid(
                kind,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &raw mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(buf))
    }
}

/// The UTF-16 string at `s`, without its NUL.
///
/// # Safety
///
/// `s` must point to a NUL-terminated UTF-16 string that outlives the result.
pub(crate) unsafe fn wide_str<'a>(s: *const u16) -> &'a [u16] {
    let mut len = 0usize;
    // SAFETY: the caller guarantees a NUL terminator, so every read up to it is in
    // bounds.
    while unsafe { *s.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` u16 values before the NUL are readable.
    unsafe { std::slice::from_raw_parts(s, len) }
}

impl std::fmt::Display for Sid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s: windows_sys::core::PWSTR = std::ptr::null_mut();
        // SAFETY: `self` holds a valid SID; `s` is a valid out pointer.
        if unsafe { ConvertSidToStringSidW(self.as_psid(), &raw mut s) } == 0 {
            return f.write_str("S-?");
        }
        // SAFETY: the call returned a NUL-terminated string.
        let text = String::from_utf16_lossy(unsafe { wide_str(s) });
        // SAFETY: allocated by ConvertSidToStringSidW, freed once.
        let _freed = unsafe { LocalFree(s as HLOCAL) };
        f.write_str(&text)
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Security::WinCapabilityInternetClientSid;

    use super::Sid;

    #[test]
    fn derived_sids_are_stable() {
        let a = Sid::app_container("openchef.test").unwrap_or_else(|e| panic!("{e}"));
        assert!(a.to_string().starts_with("S-1-15-2-"), "{a}");
        assert_eq!(Some(a), Sid::app_container("openchef.test").ok());
        let c = Sid::capability("openchef.test.cap").unwrap_or_else(|e| panic!("{e}"));
        assert!(c.to_string().starts_with("S-1-15-3-1024-"), "{c}");
        assert_eq!(Some(c.clone()), Sid::capability("openchef.test.cap").ok());
        assert_ne!(Some(c), Sid::capability("openchef.test.other").ok());
        let net = Sid::well_known(WinCapabilityInternetClientSid).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(net.to_string(), "S-1-15-3-1");
    }
}
