//! One module per command.

pub(crate) mod approvals;
pub(crate) mod away;
pub(crate) mod chat;
pub(crate) mod chef;
pub(crate) mod daemon;
pub(crate) mod doctor;
pub(crate) mod gc;
pub(crate) mod init;
pub(crate) mod mcp;
pub(crate) mod memory;
pub(crate) mod plans;
pub(crate) mod projects;
pub(crate) mod quota;
pub(crate) mod report;
pub(crate) mod tasks;
pub(crate) mod version;

use std::io::Write;

use clap::CommandFactory as _;

use crate::cli::{Cli, Command, McpCommand, PENDING};
use crate::{Deps, exit};

/// What the TUI starts with: `[tui]` from `config.toml` and the settings' default
/// permission mode for this directory. A missing or invalid file gives the defaults
/// (`openchef doctor` reports it; the TUI still opens).
fn tui_start(
    paths: &openchef_config::Paths,
    dir: Option<&std::path::Path>,
) -> anyhow::Result<openchef_tui::Start> {
    let (tui, sandbox, agents) = openchef_config::Config::load(&paths.config).map_or_else(
        |_| (openchef_config::Tui::default(), false, Vec::new()),
        |c| (c.tui, c.sandbox.default, c.agents.into_keys().collect()),
    );
    let dir = dir
        .map(|d| {
            // Not plain `canonicalize`: Windows' `\\?\C:\x` would reach the header,
            // the daemon and `git -C` (#206).
            openchef_tui::folders::canonical(d)
                .filter(|d| d.is_dir())
                .ok_or_else(|| anyhow::anyhow!("--dir {}: not a folder", d.display()))
        })
        .transpose()?;
    let cwd = dir.clone().or_else(|| std::env::current_dir().ok());
    let permissions = openchef_permissions::load(Some(&paths.settings), cwd.as_deref())
        .map_or_else(|_| openchef_core::PermissionMode::Manual, |p| p.mode)
        .to_string();
    Ok(openchef_tui::Start {
        tui,
        dir,
        permissions,
        home: Some(paths.home.clone()),
        sandbox,
        continue_last: false,
        agents,
        // Before the TUI's runtime starts threads.
        local_offset: time::UtcOffset::current_local_offset().ok(),
    })
}

/// Before the TUI's first start: no configuration means the daemon cannot start, so
/// offer to create one (D-047). Whether to open the TUI.
fn ready(out: &mut dyn Write, deps: &Deps, paths: &openchef_config::Paths) -> anyhow::Result<bool> {
    if paths.config.exists() {
        return Ok(true);
    }
    // `Stdin::read_line` locks only while it reads; init's questions read it after.
    init::offer(out, &mut |l| std::io::stdin().read_line(l), paths, |out| {
        init::run(out, deps, paths, &crate::cli::InitArgs::default())
    })
}

/// Opens the TUI, after the first-run offer when there is no configuration yet.
fn open_tui(
    out: &mut dyn Write,
    deps: &Deps,
    paths: &openchef_config::Paths,
    prefill: Option<&str>,
    dir: Option<&std::path::Path>,
    continue_last: bool,
) -> anyhow::Result<i32> {
    // A wrong `--dir` stops before the first-run offer asks anything.
    tui_start(paths, dir)?;
    if ready(out, deps, paths)? {
        // Read after the offer: it may just have written the configuration (#704).
        let start = openchef_tui::Start {
            continue_last,
            ..tui_start(paths, dir)?
        };
        openchef_tui::run(tasks::tui_connect(deps, paths), prefill, start)?;
    }
    Ok(exit::OK)
}

/// Runs the parsed command and returns its exit code.
/// `--dir` and `--continue` only set how the TUI starts; silently ignoring them would
/// run a task in the current directory instead (D-049).
fn tui_only(given: bool, command: Option<&Command>) -> anyhow::Result<()> {
    if given && !matches!(command, None | Some(Command::Pending(_))) {
        anyhow::bail!(
            "--dir and --continue only set how the TUI starts; for other commands, run them \
             in that folder"
        );
    }
    Ok(())
}

#[allow(clippy::too_many_lines, reason = "one short arm per command")]
pub(crate) fn dispatch(
    cli: Cli,
    out: &mut dyn Write,
    err: &mut dyn Write,
    deps: &Deps,
) -> anyhow::Result<i32> {
    let Cli {
        home,
        dir,
        continue_last,
        command,
    } = cli;
    let paths = || deps.paths(home.as_ref());
    tui_only(dir.is_some() || continue_last, command.as_ref())?;
    match command {
        // Like `claude` and `codex`: no command opens the TUI on a terminal; anywhere else
        // (a pipe, a script) it prints help.
        None => {
            if terminal(deps) {
                return open_tui(out, deps, &paths()?, None, dir.as_deref(), continue_last);
            }
            write!(out, "{}", Cli::command().render_long_help())?;
            Ok(exit::OK)
        }
        Some(Command::Version { json }) => version::run(out, json),
        Some(Command::Doctor { json }) => doctor::run(out, deps, &paths()?, json),
        Some(Command::Init(args)) => init::run(out, deps, &paths()?, &args),
        Some(Command::Daemon { command }) => daemon::run(out, &paths()?, &command),
        Some(Command::Plan(args)) => plans::run(out, &paths()?, &args),
        Some(Command::Status(args)) => tasks::status(out, &paths()?, &args),
        Some(Command::Logs(args)) => tasks::logs(out, &paths()?, &args),
        Some(Command::Cancel(args)) => tasks::act(out, &paths()?, &args, tasks::Action::Cancel),
        Some(Command::Approvals(args)) => approvals::list(out, &paths()?, &args),
        Some(Command::Deferred(args)) => approvals::deferred(out, &paths()?, &args),
        Some(Command::Approve(args)) => approvals::decide(
            out,
            &paths()?,
            &args.id,
            openchef_api::Verdict::Allow,
            &[],
            args.json,
        ),
        Some(Command::Deny(args)) => approvals::decide(
            out,
            &paths()?,
            &args.id,
            openchef_api::Verdict::Deny,
            &args.message,
            args.json,
        ),
        Some(Command::Answer(args)) => approvals::decide(
            out,
            &paths()?,
            &args.id,
            openchef_api::Verdict::Answer,
            &args.text,
            args.json,
        ),
        Some(Command::Retry(args)) => tasks::act(out, &paths()?, &args, tasks::Action::Retry),
        Some(Command::Merge(args)) => tasks::merge(out, &paths()?, &args),
        Some(Command::Undo(args)) => tasks::undo(out, &paths()?, &args),
        Some(Command::Diff(args)) => tasks::diff(out, &paths()?, &args),
        Some(Command::Report(args)) => report::run(out, &paths()?, &args),
        Some(Command::Quota(args)) => quota::run(out, &paths()?, &args),
        Some(Command::Projects(args)) => projects::run(out, &paths()?, &args),
        Some(Command::Chef(args)) => chef::run(out, &paths()?, &args),
        Some(Command::Memory(args)) => memory::run(out, &paths()?, &args),
        Some(Command::Away(args)) => away::run(out, &paths()?, &args),
        Some(Command::Gc(args)) => gc::run(out, &paths()?, &args),
        Some(Command::Chat(args)) => chat::run(out, err, deps, &paths()?, &args),
        Some(Command::Mcp {
            command: McpCommand::AskUser(args),
        }) => mcp::ask_user(deps, &paths()?, &args),
        Some(Command::Mcp {
            command: McpCommand::Chef,
        }) => mcp::chef(deps, &paths()?),
        Some(Command::Mcp {
            command: McpCommand::TurnEnds,
        }) => mcp::turn_ends(deps),
        Some(Command::Pending(words)) => {
            let name = words.first().map_or("", String::as_str);
            // `openchef "add rate limiting"`: the TUI with the request ready to submit.
            if let [request] = words.as_slice()
                && request.contains(char::is_whitespace)
                && terminal(deps)
            {
                return open_tui(
                    out,
                    deps,
                    &paths()?,
                    Some(request),
                    dir.as_deref(),
                    continue_last,
                );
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use super::tui_start;

    /// #206: `--dir` reaches the TUI spelled as `/cd` spells it, without the verbatim
    /// prefix `canonicalize` adds on Windows (`\?\C:\x`).
    #[test]
    fn dir_is_given_without_the_verbatim_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = openchef_config::Paths::in_home(&tmp.path().join("h")).unwrap();
        let start = tui_start(&paths, Some(tmp.path())).unwrap();
        assert_eq!(start.dir, openchef_tui::folders::canonical(tmp.path()));
        assert!(
            !start.dir.unwrap().to_string_lossy().starts_with(r"\?\"),
            "verbatim"
        );
    }
}
