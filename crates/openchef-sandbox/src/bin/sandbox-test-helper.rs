//! Test helper: `sandbox-test-helper __sandbox --policy <json> -- CMD…` behaves like
//! `openchef __sandbox` (Linux, Windows), so integration tests confine real commands.
//! `sandbox-test-helper realpath PATH` is such a command: it resolves PATH by opening it.

fn main() -> std::process::ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(2).collect();
    if std::env::args_os().nth(1).is_some_and(|a| a == "realpath") {
        let resolved = args.first().map(std::fs::canonicalize);
        return std::process::ExitCode::from(u8::from(!matches!(resolved, Some(Ok(_)))));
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
