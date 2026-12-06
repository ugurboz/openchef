//! Volumes the sandbox cannot confine: a file system without ACLs (FAT32, exFAT) lets
//! every process read and write it, `AppContainer`s included (S3 D.12 item 2).

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt as _;

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumeInformationW,
    GetVolumePathNamesForVolumeNameW,
};
use windows_sys::Win32::System::SystemServices::{FILE_PERSISTENT_ACLS, FILE_READ_ONLY_VOLUME};

/// A mounted volume without ACLs that is not read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unconfined {
    /// Where it is mounted (`D:\`), first mount point.
    pub(crate) mount: String,
    /// The file system (`FAT32`).
    pub(crate) fs: String,
}

/// The volume enumeration handle, closed on drop.
struct Find(HANDLE);

impl Drop for Find {
    fn drop(&mut self) {
        // SAFETY: a valid FindFirstVolumeW handle, closed once.
        let _closed = unsafe { FindVolumeClose(self.0) };
    }
}

fn until_nul(buf: &[u16]) -> &[u16] {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    &buf[..end]
}

/// The mount points of a volume (`\\?\Volume{…}\`), empty when it has none.
fn mounts(volume: &[u16]) -> Vec<String> {
    let mut buf = vec![0u16; 1024];
    let mut len = 0u32;
    let cap = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: `volume` is NUL-terminated; `buf` is writable for `cap` u16s.
    let ok = unsafe {
        GetVolumePathNamesForVolumeNameW(volume.as_ptr(), buf.as_mut_ptr(), cap, &raw mut len)
    };
    if ok == 0 {
        return Vec::new();
    }
    buf.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(|s| OsString::from_wide(s).to_string_lossy().into_owned())
        .collect()
}

/// The file system name and flags of a volume; `None` when it cannot be queried (an
/// empty card reader, a drive without media).
fn info(volume: &[u16]) -> Option<(String, u32)> {
    let mut fs = [0u16; 64];
    let mut flags = 0u32;
    // SAFETY: `volume` is NUL-terminated; `fs` is writable for its length; the other
    // outputs are not requested.
    let ok = unsafe {
        GetVolumeInformationW(
            volume.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut flags,
            fs.as_mut_ptr(),
            64,
        )
    };
    (ok != 0).then(|| (String::from_utf16_lossy(until_nul(&fs)), flags))
}

/// Every mounted, writable volume without ACLs. An enumeration that fails is an error,
/// never an empty list: the caller fails closed.
pub(crate) fn unconfined() -> io::Result<Vec<Unconfined>> {
    let mut name = [0u16; 64];
    // SAFETY: `name` is writable for 64 u16s, the size passed.
    let handle = unsafe { FindFirstVolumeW(name.as_mut_ptr(), 64) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let find = Find(handle);
    let mut out = Vec::new();
    loop {
        let volume: Vec<u16> = until_nul(&name).iter().copied().chain([0]).collect();
        let mounted = mounts(&volume);
        if let (Some(first), Some((fs, flags))) = (mounted.first(), info(&volume))
            && flags & FILE_PERSISTENT_ACLS == 0
            && flags & FILE_READ_ONLY_VOLUME == 0
        {
            out.push(Unconfined {
                mount: first.clone(),
                fs,
            });
        }
        // SAFETY: `find` holds a valid handle; `name` is writable for 64 u16s.
        if unsafe { FindNextVolumeW(find.0, name.as_mut_ptr(), 64) } == 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == i32::try_from(ERROR_NO_MORE_FILES).ok() {
                break;
            }
            return Err(e);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::unconfined;

    /// Every volume listed is really mounted somewhere; GitHub's runners have none.
    #[test]
    fn unconfined_volumes_have_mount_points() {
        for v in unconfined().unwrap_or_else(|e| panic!("{e}")) {
            assert!(v.mount.ends_with('\\'), "{v:?}");
            assert!(
                !v.fs.is_empty() && v.fs != "NTFS" && v.fs != "ReFS",
                "{v:?}"
            );
        }
    }
}
