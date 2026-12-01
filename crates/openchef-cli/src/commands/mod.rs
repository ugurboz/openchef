//! One module per command.

pub(crate) mod approvals;
pub(crate) mod daemon;
pub(crate) mod doctor;
pub(crate) mod init;
pub(crate) mod mcp;
pub(crate) mod plans;
pub(crate) mod quota;
pub(crate) mod tasks;
pub(crate) mod version;

use std::io::Write;

use clap::CommandFactory as _;

use crate::cli::{Cli, Command, McpCommand, PENDING};
use crate::{Deps, exit};

/// What the TUI starts with: `[tui]` from `config.toml` and the settings' default
/// permission mode for this directory. A missing or invalid file gives the defaults
/// (`openchef doctor` reports it; the TUI still opens).
fn tui_start(paths: &openchef_config::Paths) -> openchef_tui::Start {
    let tui = openchef_config::Config::load(&paths.config)
        .map_or_else(|_| openchef_config::Tui::default(), |c| c.tui);
    let cwd = std::env::current_dir().ok();
    let permissions = openchef_permissions::load(Some(&paths.settings), cwd.as_deref())
        .map_or_else(|_| openchef_core::PermissionMode::Manual, |p| p.mode)
        .to_string();
    openchef_tui::Start { tui, permissions }
}

/// Runs the parsed command and returns its exit code.
pub(crate) fn dispatch(
    cli: Cli,
    out: &mut dyn Write,
    err: &mut dyn Write,
    deps: &Deps,
) -> anyhow::Result<i32> {
    match cli.command {
        // Like `claude` and `codex`: no command opens the TUI on a terminal; anywhere else
        // (a pipe, a script) it prints help.
        None => {
            if terminal(deps) {
                let paths = deps.paths(cli.home.as_ref())?;
                openchef_tui::run(tasks::tui_connect(deps, &paths), None, tui_start(&paths))?;
                return Ok(exit::OK);
            }
            write!(out, "{}", Cli::command().render_long_help())?;
            Ok(exit::OK)
        }
        Some(Command::Version { json }) => version::run(out, json),
        Some(Command::Doctor { json }) => {
            doctor::run(out, deps, &deps.paths(cli.home.as_ref())?, json)
        }
        Some(Command::Init(args)) => init::run(out, deps, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Daemon { command }) => {
            daemon::run(out, &deps.paths(cli.home.as_ref())?, &command)
        }
        Some(Command::Run(args)) => tasks::run(out, deps, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Pipeline(args)) => {
            tasks::pipeline(out, deps, &deps.paths(cli.home.as_ref())?, &args)
        }
        Some(Command::Plan(args)) => plans::run(out, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Status(args)) => tasks::status(out, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Logs(args)) => tasks::logs(out, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Cancel(args)) => tasks::act(
            out,
            &deps.paths(cli.home.as_ref())?,
            &args,
            tasks::Action::Cancel,
        ),
        Some(Command::Approvals(args)) => {
            approvals::list(out, &deps.paths(cli.home.as_ref())?, &args)
        }
        Some(Command::Deferred(args)) => {
            approvals::deferred(out, &deps.paths(cli.home.as_ref())?, &args)
        }
        Some(Command::Approve(args)) => approvals::decide(
            out,
            &deps.paths(cli.home.as_ref())?,
            &args.id,
            openchef_api::Verdict::Allow,
            &[],
            args.json,
        ),
        Some(Command::Deny(args)) => approvals::decide(
            out,
            &deps.paths(cli.home.as_ref())?,
            &args.id,
            openchef_api::Verdict::Deny,
            &args.message,
            args.json,
        ),
        Some(Command::Answer(args)) => approvals::decide(
            out,
            &deps.paths(cli.home.as_ref())?,
            &args.id,
            openchef_api::Verdict::Answer,
            &args.text,
            args.json,
        ),
        Some(Command::Retry(args)) => tasks::act(
            out,
            &deps.paths(cli.home.as_ref())?,
            &args,
            tasks::Action::Retry,
        ),
        Some(Command::Merge(args)) => tasks::merge(out, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Quota(args)) => quota::run(out, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Mcp {
            command: McpCommand::AskUser(args),
        }) => mcp::ask_user(deps, &deps.paths(cli.home.as_ref())?, &args),
        Some(Command::Pending(words)) => {
            let name = words.first().map_or("", String::as_str);
            // `openchef "add rate limiting"`: the TUI with the request ready to submit.
            if let [request] = words.as_slice()
                && request.contains(char::is_whitespace)
                && terminal(deps)
            {
                let paths = deps.paths(cli.home.as_ref())?;
                openchef_tui::run(
                    tasks::tui_connect(deps, &paths),
                    Some(request),
                    tui_start(&paths),
                )?;
                return Ok(exit::OK);
            }
            match PENDING.iter().find(|(n, _)| *n == name) {
                Some((_, milestone)) => {
                    writeln!(
                        err,
                        "error: `openchef {name}` is not implemented yet ({milestone})"
                    )?;
                }
                None => writeln!(
                    err,
                    "error: unknown command `{name}` (see `openchef --help`)"
                )?,
            }
            Ok(exit::USAGE)
        }
    }
}

/// Whether the TUI can run: an interactive session on a terminal.
fn terminal(deps: &Deps) -> bool {
    use std::io::IsTerminal as _;
    deps.interactive && std::io::stdout().is_terminal() && std::io::stdin().is_terminal()
}
