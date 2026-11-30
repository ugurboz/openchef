//! Spike S3 harness (task card R1.3): Windows behaviour of the agent CLIs, Job Objects,
//! the AF_UNIX daemon socket, confinement and keep-awake. Findings:
//! `docs/research/s3-windows.md`. Each subcommand prints result rows.
#![cfg(windows)]
#![allow(clippy::all)]

mod awake;
mod bins;
mod cli;
mod confine;
mod job;
mod sock;
mod token;
mod tree;

const USAGE: &str = "usage: windows-spike <part> ...
  cli where | cli <claude|codex|agy> <turn|resume|eof-idle|eof-mid> [default]   (Part A)
  tree <ping|claude|codex|agy> <close|taskkill>                                 (Part B)
  socket <basic|acl|stale|serve PATH [--user-only]|connect PATH>                (Part C)
  confine <policy|verify> <none|restricted|lowil|appcontainer>                  (Part D)
  confine agent <mode> <claude|codex|agy> | confine run <mode> <cmdline>
  confine grant <mode> <dir> [r|rw] | confine revoke <mode> <dir> | confine cleanup
  awake <secs>                                                                  (Part E)";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(part) = args.first() else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let rest = &args[1..];
    match part.as_str() {
        "cli" => cli::run(rest),
        "tree" => tree::run(&rest[0], &rest[1]),
        "tree-inner" => tree::inner(&rest[0], rest[1].clone().into()),
        "socket" => sock::run(&rest[0], &rest[1..]),
        "confine" => confine::run(&rest[0], &rest[1..]),
        "awake" => awake::run(rest.first().and_then(|s| s.parse().ok()).unwrap_or(60)),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}
