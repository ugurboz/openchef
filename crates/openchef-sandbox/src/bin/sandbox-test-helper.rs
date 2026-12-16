//! Test helper: `sandbox-test-helper __sandbox --policy <json> -- CMD…` behaves like
//! `openchef __sandbox` (Linux, Windows), so integration tests confine real commands.
//! `sandbox-test-helper realpath PATH` is such a command: it resolves PATH by opening it.

fn main() -> std::process::ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
    if std::env::args_os().nth(1).is_some_and(|a| a == "realpath") {
        return match resolve(args.first().map(std::path::Path::new)) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(e) => {
                use std::io::Write as _;
                // The exit code already says that it failed.
                drop(writeln!(std::io::stderr(), "{e}"));
                std::process::ExitCode::FAILURE
            }
        };
    }
    match openchef_sandbox::run_helper(&args) {
        Ok(never) => match never {},
        Err(e) => {
            use std::io::Write as _;
            // Nothing else can report the failure.
            let _written = writeln!(std::io::stderr(), "{e}");
            std::process::ExitCode::from(125)
        }
    }
}

/// Opens `path`, then asks for its full name: the two steps of a native `realpath`.
fn resolve(path: Option<&std::path::Path>) -> Result<(), String> {
    let path = path.ok_or("no path")?;
    std::fs::symlink_metadata(path).map_err(|e| format!("attributes: {e}"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_READ_ATTRIBUTES; FILE_FLAG_BACKUP_SEMANTICS, which a directory needs.
        std::fs::OpenOptions::new()
            .access_mode(0x80)
            .custom_flags(0x0200_0000)
            .open(path)
            .map_err(|e| format!("open: {e}"))?;
    }
    std::fs::canonicalize(path).map_err(|e| format!("name: {e}"))?;
    Ok(())
}
