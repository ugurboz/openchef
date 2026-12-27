//! Windows: an `AppContainer` inside the task's Job Object (S3, D-051).
//!
//! The helper (`openchef __sandbox`) runs unconfined inside the job, opens the policy's
//! paths to the sandbox, starts the command in an `AppContainer` with its own standard
//! handles, waits, and exits with the command's exit code. Everything the command
//! starts inherits the `AppContainer` token and stays in the job.
//!
//! An `AppContainer` process reaches a file only when the file's DACL also grants the
//! container, one of its capabilities or `ALL APPLICATION PACKAGES`. The user's home
//! grants none of them, so it is closed by default; system and toolchain locations
//! grant `ALL APPLICATION PACKAGES` read and execute. Each path of the policy gets its
//! own capability SID (derived from the access and the path) and an ACE for it, so a
//! process opens exactly its own policy's paths, and an ACE left on disk opens nothing
//! to anyone else. The directories above a writable path get an ACE that lets the
//! process read their attributes and nothing else, which PowerShell needs to start in
//! its directory (D-087). ACEs are kept between runs: propagating one through a large
//! tree is slow (S3 D.12 item 6). [`release`] removes them.

mod acl;
mod sid;
mod spawn;
mod volumes;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use openchef_procs::{Spec, Stderr};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_FAILED};
use windows_sys::Win32::Security::{
    WinCapabilityInternetClientSid, WinCapabilityPrivateNetworkClientServerSid,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject,
};

use self::acl::Access;
use self::sid::Sid;
#[cfg(test)]
pub(crate) use self::sid::wide_str;
use crate::{Error, Policy, Support};

/// The `AppContainer` every sandboxed process runs in. Its SID is derived from the name.
/// `CreateProcessW` needs the container's profile, so it exists, and its directory
/// (`%LOCALAPPDATA%\Packages\openchef.sandbox`) is the one place outside the policy that
/// every sandboxed process may write (D-051).
const CONTAINER: &str = "openchef.sandbox";

/// Serializes ACL changes and profile creation between helpers: two read-modify-write
/// cycles on one DACL would lose an ACE.
const ACL_LOCK: &str = r"Local\openchef.sandbox.acl";

fn unavailable(what: &str, e: &std::io::Error) -> Error {
    Error::Unavailable(format!("{what}: {e}"))
}

/// The capability that opens `path` with `access`. Paths are lowercased: NTFS names are
/// case-insensitive.
fn capability(access: Access, path: &Path) -> Result<Sid, Error> {
    let kind = match access {
        Access::Read => "read",
        Access::Write => "write",
        Access::Attributes => "attributes",
    };
    let name = format!(
        "openchef.sandbox.{kind}:{}",
        path.to_string_lossy().to_lowercase()
    );
    Sid::capability(&name).map_err(|e| unavailable("capability SID", &e))
}

/// The capability that lets `policy`'s processes read `ancestor`'s attributes. It names
/// the home too, so the policies of one home share one ACE per ancestor, and another
/// home's `release` (a test's) never removes it.
fn ancestor_capability(policy: &Policy, ancestor: &Path) -> Result<Sid, Error> {
    let name = format!(
        "openchef.sandbox.attributes:{}|{}",
        policy.home.to_string_lossy().to_lowercase(),
        ancestor.to_string_lossy().to_lowercase()
    );
    Sid::capability(&name).map_err(|e| unavailable("capability SID", &e))
}

/// The paths a policy opens, with their access. Refuses a grant that contains a
/// private path: an inherited ACE would open it. A writable path that holds a protected
/// one is split as on Linux (#290): it is only readable, and its other entries are
/// writable one by one.
fn grants(policy: &Policy) -> Result<Vec<(PathBuf, Access)>, Error> {
    for granted in policy.writable.iter().chain(&policy.readable) {
        if let Some(p) = policy.private.iter().find(|p| p.starts_with(granted)) {
            return Err(Error::Policy(format!(
                "{} would expose the private path {}",
                granted.display(),
                p.display()
            )));
        }
    }
    let mut read = policy.readable.clone();
    let mut write = Vec::new();
    for p in &policy.writable {
        crate::policy::split(p.clone(), &policy.protected, &mut read, &mut write);
    }
    let mut out: Vec<(PathBuf, Access)> = Vec::new();
    // Codex's login file is writable twice: on its own and as an entry of `.codex`.
    for g in write
        .into_iter()
        .map(|p| (p, Access::Write))
        .chain(read.into_iter().map(|p| (p, Access::Read)))
    {
        if !out.contains(&g) {
            out.push(g);
        }
    }
    Ok(out)
}

/// The existing directories above the writable and readable paths, below their volume
/// roots, that no grant already covers, each once. PowerShell reads their attributes to
/// set its location (D-087); Node reads them to resolve a script's real path, so an npm
/// agent under `%APPDATA%\npm` starts (#510).
fn ancestors(policy: &Policy) -> Vec<PathBuf> {
    let granted = |a: &Path| {
        policy
            .writable
            .iter()
            .chain(&policy.readable)
            .any(|g| a.starts_with(g))
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for w in policy.writable.iter().chain(&policy.readable) {
        // `skip(1)`: the path itself; a path without a parent is the volume root.
        for a in w.ancestors().skip(1).filter(|a| a.parent().is_some()) {
            if !granted(a) && !out.iter().any(|o| o == a) && a.exists() {
                out.push(a.to_path_buf());
            }
        }
    }
    out
}

/// Refuses a grant that a confined process could have redirected: a writable path, or a
/// path below one, that is a junction or a symbolic link, or has one between it and the
/// writable path. A confined process can turn an empty directory it may write into a
/// junction; the next canonicalization would follow it and grant its target (say
/// `~/.ssh`) to a later session. ACL propagation itself does not follow junctions.
pub(crate) fn refuse_links(policy: &Policy) -> Result<(), Error> {
    for granted in policy.writable.iter().chain(&policy.readable) {
        for p in granted.ancestors() {
            if !policy.writable.iter().any(|w| p.starts_with(w)) {
                break;
            }
            if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(Error::Policy(format!(
                    "{} is a junction or symbolic link inside a writable path; \
                     a sandboxed process may have made it",
                    p.display()
                )));
            }
        }
    }
    Ok(())
}

/// A named mutex held while ACLs change.
struct Lock(HANDLE);

impl Lock {
    fn take() -> Result<Self, Error> {
        let name: Vec<u16> = ACL_LOCK.encode_utf16().chain([0]).collect();
        // SAFETY: the name is NUL-terminated; default security, not initially owned.
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if h.is_null() {
            return Err(unavailable("ACL lock", &std::io::Error::last_os_error()));
        }
        let lock = Self(h);
        // SAFETY: a valid mutex handle. An abandoned mutex (a helper killed while
        // granting) is acquired too; the grants it was making are idempotent.
        if unsafe { WaitForSingleObject(lock.0, INFINITE) } == WAIT_FAILED {
            return Err(unavailable("ACL lock", &std::io::Error::last_os_error()));
        }
        Ok(lock)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // SAFETY: this thread owns the mutex (acquired in `take`); the handle is closed
        // once.
        unsafe {
            let _released = ReleaseMutex(self.0);
            let _closed = CloseHandle(self.0);
        }
    }
}

/// The container's SID, its profile created first if missing. Helpers started together
/// create it one at a time: `CreateAppContainerProfile` racing itself fails with
/// `E_UNEXPECTED` or `ERROR_BAD_ENVIRONMENT`, and a process started while another
/// helper is still registering the profile fails with "file not found".
fn container() -> Result<Sid, Error> {
    let _lock = Lock::take()?;
    Sid::app_container_profile(CONTAINER).map_err(|e| unavailable("AppContainer SID", &e))
}

/// The Win32 app isolation capability that Windows 11 24H2 and later grant on the root
/// of the system volume, and nowhere else (D-051): list, traverse and read attributes,
/// which `cmd.exe` needs (it asks for the volume's information before every program it
/// starts). Without it the root is closed to every `AppContainer`.
const VOLUME_ROOT: &str = "isolatedWin32-volumeRootMinimal";

/// The `AppSilo` capability (`SECURITY_CAPABILITY_APP_SILO_RID`): the kernel accepts an
/// `isolatedWin32-` capability only in a token that also holds this one. No ACL on the
/// system grants it anything by itself (D-051).
const APP_SILO: &str = "S-1-15-3-65536";

/// The capabilities every confined process holds: the network's and the volume root's.
fn base_capabilities() -> Result<Vec<Sid>, Error> {
    Ok(vec![
        Sid::well_known(WinCapabilityInternetClientSid).map_err(|e| unavailable("SID", &e))?,
        Sid::well_known(WinCapabilityPrivateNetworkClientServerSid)
            .map_err(|e| unavailable("SID", &e))?,
        Sid::parse(APP_SILO).map_err(|e| unavailable("capability SID", &e))?,
        Sid::capability(VOLUME_ROOT).map_err(|e| unavailable("capability SID", &e))?,
    ])
}

/// Opens every existing path of `policy` to its capability and returns the
/// capabilities the confined process needs: its paths' and the base ones.
fn open(policy: &Policy) -> Result<Vec<Sid>, Error> {
    let grants = grants(policy)?;
    let mut caps = base_capabilities()?;
    let _lock = Lock::take()?;
    for (path, access) in grants {
        // Landlock skips missing paths too: an ACE needs an object to live on.
        if !path.exists() {
            continue;
        }
        let cap = capability(access, &path)?;
        acl::grant(&path, &cap, access)
            .map_err(|e| Error::Unavailable(format!("grant {}: {e}", path.display())))?;
        caps.push(cap);
    }
    for path in ancestors(policy) {
        let cap = ancestor_capability(policy, &path)?;
        match acl::grant(&path, &cap, Access::Attributes) {
            Ok(()) => caps.push(cap),
            // A directory the user may not change (`C:\Users`) stays as it is: the
            // volume root's list right already shows its attributes, and at worst
            // PowerShell starts in the root as before.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
            Err(e) => {
                return Err(Error::Unavailable(format!("grant {}: {e}", path.display())));
            }
        }
    }
    Ok(caps)
}

/// Whether an existing path of `policy` still lacks its inherited ACE. Windows writes the
/// ACE of a directory after those of everything below it (measured, #717), so a walk that
/// was cut off is still missing here. The attributes ACEs above are left out: they are
/// quick, and some directories never take one.
fn unopened(policy: &Policy) -> Result<bool, Error> {
    for (path, access) in grants(policy)? {
        // An ACL that cannot be read counts as missing: the helper then says why.
        if path.exists()
            && !acl::has_grant(&path, &capability(access, &path)?, access).unwrap_or(false)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The helper's run that only opens `policy`'s paths, if one is needed.
pub(crate) fn prepare(policy: &Policy, helper: &Path) -> Result<Option<Spec>, Error> {
    preflight(policy)?;
    if !unopened(policy)? {
        return Ok(None);
    }
    let json = serde_json::to_string(policy).map_err(|e| Error::Policy(e.to_string()))?;
    Ok(Some(Spec {
        program: helper.to_path_buf(),
        args: vec![
            crate::HELPER_COMMAND.into(),
            crate::helper::PREPARE.into(),
            json.into(),
        ],
        dir: None,
        env: std::env::var_os("SystemRoot")
            .map(|root| ("SystemRoot".into(), root))
            .into_iter()
            .collect(),
        stderr: Stderr::Piped,
    }))
}

/// Removes the ACEs the sandbox added for `policy`'s paths.
pub(crate) fn release(policy: &Policy) -> Result<(), Error> {
    let grants = grants(policy)?;
    let _lock = Lock::take()?;
    for (path, access) in grants {
        if !path.exists() {
            continue;
        }
        let cap = capability(access, &path)?;
        acl::revoke(&path, &cap, access)
            .map_err(|e| Error::Unavailable(format!("revoke {}: {e}", path.display())))?;
    }
    for path in ancestors(policy) {
        let cap = ancestor_capability(policy, &path)?;
        acl::revoke(&path, &cap, Access::Attributes)
            .map_err(|e| Error::Unavailable(format!("revoke {}: {e}", path.display())))?;
    }
    Ok(())
}

/// The null device (`> nul`, Git Bash's `/dev/null`, a child's ignored stdio).
const NULL_DEVICE: &str = r"\\.\NUL";

/// Why confined programs could not use the null device here, given whether its ACL
/// lets every `AppContainer` read it. Windows 11 grants `ALL APPLICATION PACKAGES`
/// access to `\Device\Null`; the Windows Server 2025 image does not, and there every
/// `> nul` fails with "Access is denied".
fn null_device_refusal(open: std::io::Result<bool>) -> Option<String> {
    match open {
        Ok(true) => None,
        Ok(false) => Some(
            "the null device (NUL) is closed to AppContainers on this Windows (as on \
             Windows Server), so sandboxed tools would fail on every write to it"
                .to_owned(),
        ),
        Err(e) => Some(format!("the null device's ACL: {e}")),
    }
}

/// The reasons this machine cannot confine a process to `home`'s policy: `volumes`
/// without ACLs, a null device closed to `AppContainer`s (`null`: whether it is open),
/// or `paths` (the home directory, private files) open to every `AppContainer`.
fn refusals<'a>(
    volumes: &[volumes::Unconfined],
    null: std::io::Result<bool>,
    paths: impl IntoIterator<Item = &'a Path>,
) -> Vec<String> {
    let mut out: Vec<String> = volumes
        .iter()
        .map(|v| {
            format!(
                "{} ({}) has no ACLs, so a sandboxed process could read and write it; \
                 remove its drive letter (Disk Management) or eject it",
                v.mount, v.fs
            )
        })
        .collect();
    out.extend(null_device_refusal(null));
    for p in paths {
        match acl::open_to_app_containers(p) {
            Ok(false) => {}
            Ok(true) => out.push(format!(
                "{} grants ALL APPLICATION PACKAGES read access",
                p.display()
            )),
            // A path that does not exist yet cannot be read either.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => out.push(format!("{}: {e}", p.display())),
        }
    }
    out
}

fn refuse(reasons: &[String]) -> Result<(), Error> {
    if reasons.is_empty() {
        Ok(())
    } else {
        Err(Error::Unavailable(reasons.join("; ")))
    }
}

/// Why confined programs could not start programs on `root`'s volume, given whether its
/// DACL lets the container read its attributes: `cmd.exe` asks for the volume's
/// information before it starts a program from it, and fails with "Access is denied".
fn volume_root_refusal(root: &Path, open: std::io::Result<bool>) -> Option<String> {
    match open {
        Ok(true) => None,
        Ok(false) => Some(format!(
            "{} does not let AppContainers read its attributes (Windows 11 24H2 and later \
             open only the system volume's root), so sandboxed shells could not start \
             programs from that volume",
            root.display()
        )),
        Err(e) => Some(format!("{}: {e}", root.display())),
    }
}

/// The refusals for the volume roots of System32 and of `paths`, each root once.
fn volume_root_refusals<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Vec<String> {
    let cap = match Sid::capability(VOLUME_ROOT) {
        Ok(cap) => cap,
        Err(e) => return vec![format!("the volume root capability: {e}")],
    };
    // The prefix and the root directory: `C:\`, or `\\?\C:\` for a canonical path.
    let root_of = |p: &Path| -> PathBuf { p.components().take(2).collect() };
    let mut roots = vec![root_of(&system32())];
    for p in paths {
        let root = root_of(p);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
        .iter()
        .filter_map(|r| volume_root_refusal(r, acl::attributes_open_to(r, &cap)))
        .collect()
}

/// What `wrap` checks before it hands out a confined spec.
pub(crate) fn preflight(policy: &Policy) -> Result<(), Error> {
    grants(policy)?;
    let paths =
        std::iter::once(policy.home.as_path()).chain(policy.private.iter().map(PathBuf::as_path));
    let mut reasons = refusals(&unconfined_volumes()?, null_device_open(), paths);
    reasons.extend(volume_root_refusals(
        policy
            .writable
            .iter()
            .chain(&policy.readable)
            .map(PathBuf::as_path),
    ));
    refuse(&reasons)
}

/// Whether the null device lets every `AppContainer` read it.
fn null_device_open() -> std::io::Result<bool> {
    acl::open_to_app_containers(Path::new(NULL_DEVICE))
}

/// The volumes without ACLs; failing to list them fails closed.
fn unconfined_volumes() -> Result<Vec<volumes::Unconfined>, Error> {
    volumes::unconfined().map_err(|e| unavailable("list the volumes", &e))
}

/// `%SystemRoot%\System32`.
fn system32() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
    PathBuf::from(root).join("System32")
}

/// Starts `cmd /d /c exit 7` in the `AppContainer` with the capabilities every confined
/// process holds: the APIs exist and work here, and the kernel accepts the capabilities.
pub(crate) fn check() -> Result<Support, Error> {
    let home = std::env::home_dir();
    let mut reasons = refusals(&unconfined_volumes()?, null_device_open(), home.as_deref());
    reasons.extend(volume_root_refusals([]));
    refuse(&reasons)?;
    let container = container()?;
    let dir = system32();
    let cmd = dir.join("cmd.exe");
    let args: Vec<OsString> = ["/d", "/c", "exit 7"].map(OsString::from).to_vec();
    let launch = spawn::Launch {
        program: &cmd,
        command_line: crate::cmdline::command_line(&cmd, &args)?,
        container: &container,
        capabilities: &base_capabilities()?,
        dir: Some(&dir),
        stdio: false,
    };
    match spawn::run(&launch) {
        Ok(7) => Ok(Support {
            mechanism: "appcontainer",
            detail: "AppContainer in the task's Job Object; agy cannot run sandboxed \
                     (its login is in Credential Manager)"
                .to_owned(),
        }),
        Ok(code) => Err(Error::Unavailable(format!(
            "a test command in an AppContainer exited with {code}, not 7"
        ))),
        Err(e) => Err(unavailable("cannot start a process in an AppContainer", &e)),
    }
}

/// This process's working directory with its long names, without the `\\?\` prefix
/// that `cmd.exe` refuses; `None` (inherit it as it is) when it cannot be resolved.
///
/// A confined process cannot turn a short name (`C:\Users\RUNNER~1`) into its long
/// one: that lists the parent directories, and the profile directories above the
/// worktree are closed to it. `cmd.exe` then fails every `nul` redirection and every
/// child it starts with "Access is denied", and PowerShell fails on its own directory.
fn long_work_dir() -> Option<PathBuf> {
    let full = std::env::current_dir().ok()?.canonicalize().ok()?;
    let text = full.to_str()?;
    let plain = match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(text).to_owned(),
    };
    Some(PathBuf::from(plain))
}

/// The helper: open the policy's paths, run the command confined, exit with its code.
/// With `--prepare <json>` it only opens the paths.
pub(crate) fn run_helper(args: &[OsString]) -> Result<std::convert::Infallible, Error> {
    if let [flag, json] = args
        && flag == crate::helper::PREPARE
    {
        let policy: Policy = json
            .to_str()
            .and_then(|j| serde_json::from_str(j).ok())
            .ok_or_else(|| Error::Helper("usage: __sandbox --prepare <json>".into()))?;
        open(&policy.canonical()?)?;
        std::process::exit(0);
    }
    let (given, cmd) = crate::helper::parse_raw(args)?;
    // `wrap` sent canonical paths: a link refused now appeared since.
    let policy = given.canonical()?;
    let [program, rest @ ..] = cmd else {
        return Err(Error::Helper("no command".into()));
    };
    // Everything that can refuse runs before an ACL changes.
    let path = std::env::var_os("PATH");
    let program = crate::cmdline::resolve(Path::new(program), path.as_deref())?;
    let command_line = crate::cmdline::command_line(&program, rest)?;
    let container = container()?;
    let caps = open(&policy)?;
    let work_dir = long_work_dir();
    let launch = spawn::Launch {
        program: &program,
        command_line,
        container: &container,
        capabilities: &caps,
        dir: work_dir.as_deref(),
        stdio: true,
    };
    let code = spawn::run(&launch)
        .map_err(|e| Error::Unavailable(format!("start {} confined: {e}", program.display())))?;
    // The exit code is the command's, bit for bit (NTSTATUS codes included).
    std::process::exit(i32::from_ne_bytes(code.to_ne_bytes()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use windows_sys::Win32::Security::WinBuiltinAnyPackageSid;

    use super::sid::Sid;
    use super::volumes::Unconfined;
    use super::{Access, acl, ancestors, capability, grants, refusals, refuse_links};
    use crate::Policy;

    #[test]
    fn volumes_without_acls_are_refused() {
        let fat = Unconfined {
            mount: r"E:\".to_owned(),
            fs: "FAT32".to_owned(),
        };
        let reasons = refusals(&[fat], Ok(true), []);
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert!(
            reasons[0].contains(r"E:\ (FAT32)") && reasons[0].contains("drive letter"),
            "names the volume and how to remove it: {}",
            reasons[0]
        );
    }

    #[test]
    fn a_home_open_to_every_app_container_is_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path().join("home");
        let secret = home.join("secret.txt");
        std::fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&secret, "s").unwrap_or_else(|e| panic!("{e}"));
        let missing = home.join("missing");
        assert_eq!(
            refusals(
                &[],
                Ok(true),
                [home.as_path(), secret.as_path(), missing.as_path()]
            ),
            Vec::<String>::new(),
            "a profile directory is closed to AppContainers"
        );
        let any = Sid::well_known(WinBuiltinAnyPackageSid).unwrap_or_else(|e| panic!("{e}"));
        acl::grant(&home, &any, Access::Read).unwrap_or_else(|e| panic!("{e}"));
        let reasons = refusals(&[], Ok(true), [home.as_path(), secret.as_path()]);
        assert_eq!(
            reasons.len(),
            2,
            "the home and, inherited, its file: {reasons:?}"
        );
        assert!(
            reasons
                .iter()
                .all(|r| r.contains("ALL APPLICATION PACKAGES"))
        );
    }

    /// Windows Server's `\Device\Null` grants `AppContainer`s nothing: refused, as is
    /// an ACL that cannot be read; this machine's own null device is checked too.
    #[test]
    fn a_null_device_closed_to_app_containers_is_refused() {
        let closed = refusals(&[], Ok(false), []);
        assert_eq!(closed.len(), 1, "{closed:?}");
        assert!(closed[0].contains("null device"), "{}", closed[0]);
        let unreadable = refusals(&[], Err(std::io::Error::other("denied")), []);
        assert!(unreadable[0].contains("denied"), "{unreadable:?}");
        assert_eq!(refusals(&[], Ok(true), []), Vec::<String>::new());
        assert!(
            super::null_device_open().is_ok(),
            "the null device's ACL can be read"
        );
    }

    /// The SID Windows 11 24H2 grants on `C:\` (`icacls C:\`), derived from its name.
    #[test]
    fn the_volume_root_capability_is_the_one_windows_grants() {
        let sid = Sid::capability(super::VOLUME_ROOT).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            sid.to_string(),
            "S-1-15-3-65536-1888954469-739942743-1668119174-2468466756-4239452838-\
             1296943325-355587736-700089176"
        );
    }

    /// A volume root closed to the capability is refused with the reason; a directory
    /// opens once it grants the capability; this machine's system root can be read.
    #[test]
    fn a_volume_root_closed_to_app_containers_is_refused() {
        let root = PathBuf::from(r"E:\");
        let closed = super::volume_root_refusal(&root, Ok(false));
        assert!(
            closed
                .as_deref()
                .is_some_and(|r| r.contains(r"E:\") && r.contains("start programs")),
            "{closed:?}"
        );
        assert_eq!(super::volume_root_refusal(&root, Ok(true)), None);
        let failed = super::volume_root_refusal(&root, Err(std::io::Error::other("denied")));
        assert!(failed.is_some_and(|r| r.contains("denied")));

        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let cap = Sid::capability(super::VOLUME_ROOT).unwrap_or_else(|e| panic!("{e}"));
        let open = |p| acl::attributes_open_to(p, &cap).unwrap_or_else(|e| panic!("{e}"));
        assert!(!open(dir.path()), "a profile directory is closed");
        acl::grant(dir.path(), &cap, Access::Read).unwrap_or_else(|e| panic!("{e}"));
        assert!(open(dir.path()), "an ACE for the capability opens it");
        let system = super::system32();
        let system_root: PathBuf = system.components().take(2).collect();
        assert!(acl::attributes_open_to(&system_root, &cap).is_ok());
    }

    /// #290: a writable state home holding protected paths is only readable; its
    /// other entries are writable, its protected ones readable, a link is not granted.
    #[test]
    fn protected_paths_split_their_directory() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path().to_path_buf();
        let state = home.join(".codex");
        for d in ["sessions", "plugins/cache"] {
            std::fs::create_dir_all(state.join(d)).unwrap_or_else(|e| panic!("{e}"));
        }
        for f in ["config.toml", "auth.json", "state_5.sqlite"] {
            std::fs::write(state.join(f), "x").unwrap_or_else(|e| panic!("{e}"));
        }
        junction(&state.join("link"), &home);
        let p = Policy {
            home: home.clone(),
            writable: vec![state.clone(), state.join("auth.json")],
            protected: vec![state.join("config.toml"), state.join("plugins")],
            ..Policy::default()
        };
        let g = grants(&p).unwrap_or_else(|e| panic!("{e}"));
        let has = |p: PathBuf, a: Access| g.iter().filter(|x| **x == (p.clone(), a)).count();
        assert_eq!(has(state.clone(), Access::Read), 1, "{g:?}");
        assert_eq!(has(state.clone(), Access::Write), 0, "{g:?}");
        for w in ["sessions", "auth.json", "state_5.sqlite"] {
            assert_eq!(has(state.join(w), Access::Write), 1, "{w}: {g:?}");
        }
        for r in ["config.toml", "plugins"] {
            assert_eq!(has(state.join(r), Access::Read), 1, "{r}: {g:?}");
            assert!(
                !g.iter()
                    .any(|(p, a)| *a == Access::Write && state.join(r).starts_with(p)),
                "{r} writable: {g:?}"
            );
        }
        assert!(
            !g.iter().any(|(p, _)| p.starts_with(state.join("link"))),
            "a junction's target was granted: {g:?}"
        );
    }

    /// #717: a new path needs a walk; an opened one does not, nor does a missing one.
    #[test]
    fn only_a_path_without_its_ace_is_unopened() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let ws = dir.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap_or_else(|e| panic!("{e}"));
        let policy = Policy {
            home: dir.path().to_path_buf(),
            writable: vec![ws.clone()],
            readable: vec![dir.path().join("missing")],
            ..Policy::default()
        };
        let unopened = || super::unopened(&policy).unwrap_or_else(|e| panic!("{e}"));
        assert!(unopened(), "a new path");
        super::open(&policy).unwrap_or_else(|e| panic!("{e}"));
        assert!(!unopened(), "its ACE is there");
        super::release(&policy).unwrap_or_else(|e| panic!("{e}"));
        assert!(unopened(), "released");
    }

    #[test]
    fn private_paths_are_never_granted() {
        let home = PathBuf::from(r"C:\h");
        let p = Policy {
            home: home.clone(),
            writable: vec![home.clone()],
            readable: Vec::new(),
            private: vec![home.join(".openchef").join("state.db")],
            protected: Vec::new(),
        };
        assert!(
            grants(&p).is_err(),
            "granting the home would expose the state"
        );
        let ok = Policy {
            writable: vec![home.join("ws")],
            readable: vec![home.join(".cargo")],
            ..p
        };
        let g = grants(&ok).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            g,
            [
                (home.join("ws"), Access::Write),
                (home.join(".cargo"), Access::Read)
            ]
        );
    }

    /// Each existing directory above a writable path once, the volume root and
    /// directories a grant already covers left out.
    #[test]
    fn ancestors_are_listed_once_below_the_volume_root() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path().join("h");
        let writable = vec![
            home.join("ws"),
            home.join("ws").join("sub"),
            home.join("tmp").join("t"),
            home.join("a").join("b"),
        ];
        for w in &writable {
            std::fs::create_dir_all(w).unwrap_or_else(|e| panic!("{e}"));
        }
        let p = Policy {
            home: home.clone(),
            writable: [writable, vec![home.join("missing").join("m")]].concat(),
            readable: vec![home.join("tmp"), home.join("r").join("npm")],
            private: Vec::new(),
            protected: Vec::new(),
        };
        std::fs::create_dir_all(home.join("r").join("npm")).unwrap_or_else(|e| panic!("{e}"));
        let mut want: Vec<PathBuf> = home
            .ancestors()
            .filter(|a| a.parent().is_some())
            .map(PathBuf::from)
            .collect();
        want.push(home.join("a"));
        want.push(home.join("r"));
        assert_eq!(ancestors(&p), want);
    }

    /// `mklink /J link target`: a junction needs no privilege, so a confined process can
    /// make one in any directory it may write.
    fn junction(link: &std::path::Path, target: &std::path::Path) {
        let out = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(out.status.success(), "{out:?}");
    }

    #[test]
    fn junctions_inside_writable_paths_are_refused() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let home = dir.path().to_path_buf();
        let ws = home.join("ws");
        let ssh = home.join(".ssh");
        let tools = home.join("tools");
        for d in [&ws, &ssh, &tools] {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
        }
        let policy = |writable: Vec<PathBuf>, readable: Vec<PathBuf>| Policy {
            home: home.clone(),
            writable,
            readable,
            private: Vec::new(),
            protected: Vec::new(),
        };
        assert!(
            refuse_links(&policy(vec![ws.clone()], vec![ws.join("sub").join("x")])).is_ok(),
            "control: no link"
        );
        junction(&ws.join("sub"), &ssh);
        // Through `canonical`, which every caller resolves the paths with.
        let err = |p: &Policy| {
            p.canonical()
                .is_err_and(|e| e.to_string().contains("junction"))
        };
        assert!(
            err(&policy(vec![ws.join("sub")], Vec::new())),
            "a writable link"
        );
        assert!(
            err(&policy(vec![ws.clone()], vec![ws.join("sub").join("x")])),
            "a link between a readable path and the writable one above it"
        );
        assert!(
            refuse_links(&policy(vec![ws.clone()], Vec::new())).is_ok(),
            "a link below a grant is harmless: access checks the target's own ACL"
        );
        let linked_tools = home.join("linked-tools");
        junction(&linked_tools, &tools);
        assert!(
            refuse_links(&policy(vec![ws], vec![linked_tools])).is_ok(),
            "a readable link outside every writable path is the user's own"
        );
    }

    #[test]
    fn one_capability_per_path_and_access() {
        let cap = |a, p: &str| capability(a, &PathBuf::from(p)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            cap(Access::Write, r"C:\W"),
            cap(Access::Write, r"c:\w"),
            "case-insensitive"
        );
        assert_ne!(cap(Access::Write, r"C:\w"), cap(Access::Read, r"C:\w"));
        assert_ne!(cap(Access::Write, r"C:\w"), cap(Access::Write, r"C:\w2"));
    }
}
