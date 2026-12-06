//! Test helper: `daemon-sandbox-helper __sandbox --policy <json> -- CMD…` behaves like
//! `openchef __sandbox` (Linux, Windows), so the daemon's own tests confine real
//! verification commands (the overnight e2e, R7.5). It starts no async runtime: the
//! helper confines this process's only thread and then execs.

fn main() -> std::process::ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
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
