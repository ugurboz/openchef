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
    GetSecurityDescriptorControl, INHERIT_ONLY_ACE, INHERITED_ACE, InitializeSecurityDescriptor,
    NO_INHERITANCE, PSECURITY_DESCRIPTOR, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED,
    SECURITY_DESCRIPTOR, SUB_CONTAINERS_AND_OBJECTS_INHERIT, SetFileSecurityW,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl, WinBuiltinAnyPackageSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, SYNCHRONIZE,
};
use windows_sys::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION,
};

use super::sid::Sid;

/// What a grant allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Read, list and execute.
    Read,
    /// Read, write, create, delete and execute ("modify" without changing the ACL).
    Write,
    /// Read attributes, on that directory alone: what PowerShell needs on each ancestor
    /// of its location (D-087). `SYNCHRONIZE` lets a program open the directory to do so
    /// (`CreateFileW` always asks for it), as Node's native `realpath` does (D-107). It
    /// reveals no names.
    Attributes,
}

impl Access {
    pub(crate) const fn mask(self) -> u32 {
        match self {
            Self::Read => FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
            Self::Write => FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE,
            Self::Attributes => FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        }
    }

    /// Whether the ACE is inherited by everything below a directory. An attributes ACE
    /// is not, so setting it need not walk the tree below (a profile holds a lot).
    const fn inherits(self) -> bool {
        match self {
            Self::Read | Self::Write => true,
            Self::Attributes => false,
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

/// Applies one explicit-access entry for `access` to `path`. An inherited grant goes
/// through `SetNamedSecurityInfoW`, which propagates it to everything below a directory;
/// an attributes grant is set on `path` alone, which leaves the tree below untouched.
fn apply(path: &Path, sid: &Sid, access: Access, mode: i32) -> io::Result<()> {
    let dacl = Dacl::of(path)?;
    let inherit = access.inherits() && path.is_dir();
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: if mode == GRANT_ACCESS {
            access.mask()
        } else {
            0
        },
        grfAccessMode: mode,
        grfInheritance: if inherit {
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
    let set = if access.inherits() {
        set_propagated(path, new)
    } else {
        set_here(path, &dacl, new)
    };
    // SAFETY: allocated by SetEntriesInAclW, freed once.
    let _freed = unsafe { LocalFree(new as HLOCAL) };
    set
}

/// Sets `acl` as `path`'s DACL and propagates it below; owner, group and SACL stay.
fn set_propagated(path: &Path, acl: *mut ACL) -> io::Result<()> {
    // SAFETY: the path is NUL-terminated and `acl` is a valid ACL.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            wide(path).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            acl,
            std::ptr::null(),
        )
    };
    if rc != 0 {
        return Err(win32(rc));
    }
    Ok(())
}

/// Sets `acl` as `path`'s DACL on `path` alone, keeping the old DACL's protected and
/// auto-inherited flags (`old`): `SetFileSecurityW` does not propagate.
fn set_here(path: &Path, old: &Dacl, acl: *mut ACL) -> io::Result<()> {
    const KEPT: u16 = SE_DACL_AUTO_INHERITED | SE_DACL_PROTECTED;
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: zeroed is a valid bit pattern for this plain C struct; it is initialized
    // below before use.
    let mut sd: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let psd: PSECURITY_DESCRIPTOR = (&raw mut sd).cast();
    // SAFETY: `old.sd` is a valid descriptor; `psd` points to a writable descriptor that
    // outlives every call; `acl` is a valid ACL that outlives `sd`'s use.
    let ok = unsafe {
        GetSecurityDescriptorControl(old.sd, &raw mut control, &raw mut revision) != 0
            && InitializeSecurityDescriptor(psd, SECURITY_DESCRIPTOR_REVISION) != 0
            && SetSecurityDescriptorDacl(psd, 1, acl, 0) != 0
            && SetSecurityDescriptorControl(psd, KEPT, control & KEPT) != 0
            && SetFileSecurityW(wide(path).as_ptr(), DACL_SECURITY_INFORMATION, psd) != 0
    };
    if !ok {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Grants `sid` `access` on `path` (inherited by everything below a directory, except an
/// attributes grant), unless the ACE is already there.
pub(crate) fn grant(path: &Path, sid: &Sid, access: Access) -> io::Result<()> {
    if has_grant(path, sid, access)? {
        return Ok(());
    }
    apply(path, sid, access, GRANT_ACCESS)
}

/// Removes every explicit ACE for `sid`, granted with `access`, from `path` (and the ACEs
/// inherited from it).
pub(crate) fn revoke(path: &Path, sid: &Sid, access: Access) -> io::Result<()> {
    let present = Dacl::of(path)?.allowed().into_iter().any(|(s, _, flags)| {
        s.is_some_and(|s| same(s, sid)) && u32::from(flags) & INHERITED_ACE == 0
    });
    if !present {
        return Ok(());
    }
    apply(path, sid, access, REVOKE_ACCESS)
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
