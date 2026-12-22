//! A real daemon for `start_detached` tests: serves the home given as the first
//! argument until stopped. `--fail <text>` instead reports `text` the way `openchef`
//! reports an error and exits, as a daemon with an invalid configuration does.
//! `--hang` stands for an agent CLI that never answers (#575): it says nothing for a
//! minute, then exits. `--console` fails like `--fail`, saying whether it has a console.

use std::collections::HashMap;
use std::process::ExitCode;

use openchef_config::Paths;
use openchef_daemon::{Options, run};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> ExitCode {
    let Some(home) = std::env::args_os().nth(1) else {
        return ExitCode::from(2);
    };
    if home == "--hang" {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        return ExitCode::SUCCESS;
    }
    if home == "--console" {
        use std::io::Write as _;
        // `CONOUT$` opens only in a process with a console (Windows).
        let console = std::fs::OpenOptions::new().write(true).open("CONOUT$");
        // Nothing else can report it; the exit code says it failed either way.
        let _logged = writeln!(std::io::stderr(), "error: console {}", console.is_ok());
        return ExitCode::FAILURE;
    }
    if home == "--fail" {
        use std::io::Write as _;
        let text = std::env::args().nth(2).unwrap_or_default();
        // Nothing else can report it; the exit code says it failed either way.
        let _logged = writeln!(std::io::stderr(), "error: {text}");
        return ExitCode::FAILURE;
    }
    let Ok(paths) = Paths::in_home(std::path::Path::new(&home)) else {
        return ExitCode::from(2);
    };
    let options = Options {
        paths,
        version: "test".to_owned(),
        methods: HashMap::new(),
        on_stop: None,
        init: None,
        shutdown: CancellationToken::new(),
    };
    match run(options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            use std::io::Write as _;
            let _logged = writeln!(std::io::stderr(), "{e}");
            ExitCode::FAILURE
        }
    }
}
