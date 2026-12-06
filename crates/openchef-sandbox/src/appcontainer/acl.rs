//! The ACEs that open a path to one capability, and the checks that a path is closed to
//! every `AppContainer`.

use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use windows_sys::Win32::Foundation::{GENERIC_ALL, GENERIC_READ, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetNamedSecurityInfoW, REVOKE_ACCESS, SE_FILE_OBJECT,
    SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    INHERIT_ONLY_ACE, INHERITED_ACE, NO_INHERITANCE, PSECURITY_DESCRIPTOR,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, WinBuiltinAnyPackageSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES,
};
use windows_sys::Win32::System::SystemServices::ACCESS_ALLOWED_ACE_TYPE;

use super::sid::Sid;

/// What a grant allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Read, list and execute.
    Read,
    /// Read, write, create, delete and execute ("modify" without changing the ACL).
    Write,
}

impl Access {
    pub(crate) const fn mask(self) -> u32 {
        match self {
            Self::Read => FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            Self::Write => FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE,
        }
    }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn win32(rc: u32) -> io::Error {
    io::Error::from_raw_os_error(i32::try_from(rc).unwrap_or(i32::MAX))
}

/// A path's DACL with the security descriptor that owns it, freed on drop.
struct Dacl {
    sd: PSECURITY_DESCRIPTOR,
    acl: *mut ACL,
}

impl Drop for Dacl {
    fn drop(&mut self) {
        // SAFETY: allocated by GetNamedSecurityInfoW, freed once.
        let _freed = unsafe { LocalFree(self.sd as HLOCAL) };
    }
}

impl Dacl {
    fn of(path: &Path) -> io::Result<Self> {
        let mut acl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: the path is NUL-terminated; the out pointers are valid; owner, group
        // and SACL are not requested.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                wide(path).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut acl,
                std::ptr::null_mut(),
                &raw mut sd,
            )
        };
        if rc != 0 {
            return Err(win32(rc));
        }
        Ok(Self { sd, acl })
    }

    /// The allow ACEs as (SID pointer, mask, flags); valid while `self` lives. A null
    /// DACL (everyone allowed) is reported as one ACE for `None`.
    fn allowed(&self) -> Vec<(Option<*mut core::ffi::c_void>, u32, u8)> {
        if self.acl.is_null() {
            return vec![(None, u32::MAX, 0)];
        }
        // SAFETY: a non-null DACL from GetNamedSecurityInfoW is a valid ACL.
        let count = u32::from(unsafe { (*self.acl).AceCount });
        let mut out = Vec::new();
        for i in 0..count {
            let mut ace: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `i` is below the ACL's ACE count.
            if unsafe { GetAce(self.acl, i, &raw mut ace) } == 0 {
                continue;
            }
            // SAFETY: every ACE starts with an ACE_HEADER.
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            if u32::from(header.AceType) != ACCESS_ALLOWED_ACE_TYPE {
                continue;
            }
            let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: an ACCESS_ALLOWED_ACE's SID starts at `SidStart`.
            let (mask, sid) = unsafe { ((*allowed).Mask, (&raw mut (*allowed).SidStart).cast()) };
            out.push((Some(sid), mask, header.AceFlags));
        }
        out
    }
}

fn same(a: *mut core::ffi::c_void, b: &Sid) -> bool {
    // SAFETY: both point to valid SIDs.
    unsafe { EqualSid(a, b.as_psid()) != 0 }
}

/// Whether `path` itself carries an explicit ACE granting `sid` at least `access`.
pub(crate) fn has_grant(path: &Path, sid: &Sid, access: Access) -> io::Result<bool> {
    let dacl = Dacl::of(path)?;
    let want = access.mask();
    Ok(dacl.allowed().into_iter().any(|(s, mask, flags)| {
        s.is_some_and(|s| same(s, sid))
            && mask & want == want
            && u32::from(flags) & INHERITED_ACE == 0
    }))
}

/// Applies one explicit-access entry to `path`; `SetNamedSecurityInfoW` propagates the
/// result to the inherited ACEs of everything below a directory.
fn apply(path: &Path, sid: &Sid, mask: u32, mode: i32) -> io::Result<()> {
    let dacl = Dacl::of(path)?;
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: mode,
        grfInheritance: if path.is_dir() {
            SUB_CONTAINERS_AND_OBJECTS_INHERIT
        } else {
            NO_INHERITANCE
        },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.as_psid().cast(),
        },
    };
    let mut new: *mut ACL = std::ptr::null_mut();
    // SAFETY: one valid entry whose SID outlives the call; the old ACL belongs to `dacl`.
    let rc = unsafe { SetEntriesInAclW(1, &raw const entry, dacl.acl, &raw mut new) };
    if rc != 0 {
        return Err(win32(rc));
    }
    // SAFETY: the path is NUL-terminated and `new` is a valid ACL; owner, group and
    // SACL stay as they are.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            new,
            std::ptr::null(),
        )
    };
    // SAFETY: allocated by SetEntriesInAclW, freed once.
    let _freed = unsafe { LocalFree(new as HLOCAL) };
    if rc != 0 {
        return Err(win32(rc));
    }
    Ok(())
}

/// Grants `sid` `access` on `path` (inherited by everything below a directory), unless
/// the ACE is already there.
pub(crate) fn grant(path: &Path, sid: &Sid, access: Access) -> io::Result<()> {
    if has_grant(path, sid, access)? {
        return Ok(());
    }
    apply(path, sid, access.mask(), GRANT_ACCESS)
}

/// Removes every explicit ACE for `sid` from `path` (and the ACEs inherited from it).
pub(crate) fn revoke(path: &Path, sid: &Sid) -> io::Result<()> {
    let present = Dacl::of(path)?.allowed().into_iter().any(|(s, _, flags)| {
        s.is_some_and(|s| same(s, sid)) && u32::from(flags) & INHERITED_ACE == 0
    });
    if !present {
        return Ok(());
    }
    apply(path, sid, 0, REVOKE_ACCESS)
}

/// Whether `path` lets `cap` (or every `AppContainer`) read its attributes: an allow ACE
/// on `path` itself for `cap` or `ALL APPLICATION PACKAGES`, or no DACL at all.
pub(crate) fn attributes_open_to(path: &Path, cap: &Sid) -> io::Result<bool> {
    let any = Sid::well_known(WinBuiltinAnyPackageSid)?;
    let read = FILE_READ_ATTRIBUTES | GENERIC_READ | GENERIC_ALL;
    Ok(Dacl::of(path)?
        .allowed()
        .into_iter()
        .any(|(s, mask, flags)| {
            mask & read != 0
                && u32::from(flags) & INHERIT_ONLY_ACE == 0
                && s.is_none_or(|s| same(s, &any) || same(s, cap))
        }))
}

/// Whether `path` lets every `AppContainer` read or list it: an allow ACE for
/// `ALL APPLICATION PACKAGES` with read access, or no DACL at all.
pub(crate) fn open_to_app_containers(path: &Path) -> io::Result<bool> {
    let any = Sid::well_known(WinBuiltinAnyPackageSid)?;
    // FILE_READ_DATA for files is the same bit; an ACE may also hold the generic rights
    // that map to it.
    let read = FILE_LIST_DIRECTORY | GENERIC_READ | GENERIC_ALL;
    Ok(Dacl::of(path)?
        .allowed()
        .into_iter()
        .any(|(s, mask, _)| mask & read != 0 && s.is_none_or(|s| same(s, &any))))
}
