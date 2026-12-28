//! `openchef daemon run|start|stop|status`.

use std::io::Write;
use std::time::Duration;

use anyhow::Context as _;
use openchef_api::Client;
use openchef_config::Paths;
use openchef_daemon::{Detached, STOP_TIMEOUT, daemon_options, start_detached};
use serde::Serialize;
use serde_json::json;
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;

use crate::cli::DaemonCommand;
use crate::commands::version::BuildInfo;
use crate::exit;

/// Bounds the wait for a background daemon to answer.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Bounds `daemon stop`: the daemon's own shutdown bound plus slack.
const STOP_WAIT: Duration = Duration::from_secs(STOP_TIMEOUT.as_secs() + 5);
/// The name clients introduce themselves with.
pub(crate) const CLIENT_NAME: &str = "openchef-cli";

pub(crate) fn run(
    out: &mut dyn Write,
    paths: &Paths,
    command: &DaemonCommand,
) -> anyhow::Result<i32> {
    match command {
        DaemonCommand::Run => foreground(paths),
        DaemonCommand::Start(f) => client_runtime()?.block_on(start(out, paths, f.json)),
        DaemonCommand::Stop(f) => client_runtime()?.block_on(stop(out, paths, f.json)),
        DaemonCommand::Status(f) => client_runtime()?.block_on(status(out, paths, f.json)),
    }
}

/// A runtime for one client command: the CLI does nothing concurrently.
pub(crate) fn client_runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the async runtime")
}

/// The daemon itself, in the foreground (what `daemon start` launches). Interrupt and
/// terminate signals stop it gracefully.
fn foreground(paths: &Paths) -> anyhow::Result<i32> {
    // Read while this process has one thread: Unix platforms cannot tell the local
    // offset safely once the runtime's threads run. Unknown means UTC.
    let local_offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("start the async runtime")?;
    let ended = rt.block_on(async {
        let shutdown = CancellationToken::new();
        let signals = tokio::spawn(on_signal(shutdown.clone()));
        let options = daemon_options(
            paths.clone(),
            BuildInfo::current().version.to_owned(),
            shutdown,
            local_offset,
        );
        let result = openchef_daemon::run(options).await;
        signals.abort();
        result?;
        Ok(exit::OK)
    });
    // A CLI may still list its models; dropping the runtime would keep this process for
    // the 20 s that may take, long after `daemon stop` said it stopped.
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    ended
}

/// Cancels `shutdown` on Ctrl-C or SIGTERM; on Windows also on Ctrl-Break, closing the
/// console, log-off and system shutdown.
async fn on_signal(shutdown: CancellationToken) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            // Without a SIGTERM handler Ctrl-C and `daemon stop` still work.
            if tokio::signal::ctrl_c().await.is_ok() {
                shutdown.cancel();
            }
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_logoff, ctrl_shutdown};
        // Closing the console, logging off and shutting down give the process about
        // 5 s before Windows ends it; tokio holds the event until then. A handler that
        // cannot be installed leaves `daemon stop` and the others as the way out.
        let (Ok(mut brk), Ok(mut close), Ok(mut logoff), Ok(mut down)) =
            (ctrl_break(), ctrl_close(), ctrl_logoff(), ctrl_shutdown())
        else {
            if tokio::signal::ctrl_c().await.is_ok() {
                shutdown.cancel();
            }
            return;
        };
        tokio::select! {
            r = tokio::signal::ctrl_c() => if r.is_err() { return },
            _ = brk.recv() => {}
            _ = close.recv() => {}
            _ = logoff.recv() => {}
            _ = down.recv() => {}
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        // A failed handler leaves `daemon stop` as the way out.
        if tokio::signal::ctrl_c().await.is_err() {
            return;
        }
    }
    shutdown.cancel();
}

/// Launches this executable's `daemon run` in the background and waits until it
/// answers.
pub(crate) async fn launch(paths: &Paths) -> anyhow::Result<openchef_api::InitializeResult> {
    let exe = std::env::current_exe().context("locate the openchef executable")?;
    let mut args = vec!["daemon".into(), "run".into()];
    args.extend(["--home".into(), paths.home.clone().into_os_string()]);
    let detached = Detached {
        exe,
        args,
        env: None,
        log_path: paths.logs.join("daemon.log"),
        socket: paths.socket.clone(),
        timeout: START_TIMEOUT,
    };
    Ok(start_detached(&detached).await?)
}

/// Starts the daemon the way `deps` says: this executable's, unless a test replaces it.
pub(crate) async fn start_with(
    start: Option<&crate::StartDaemon>,
    paths: &Paths,
) -> anyhow::Result<()> {
    match start {
        Some(start) => start(paths),
        None => launch(paths).await.map(drop),
    }
}

/// `c`, or a connection to a new daemon when the one on `c` is from before an update and
/// nothing works on it (D-132). While something does, the old one stays: a restart would
/// cut a turn short.
pub(crate) async fn renewed(
    c: Client,
    start: Option<&crate::StartDaemon>,
    paths: &Paths,
) -> anyhow::Result<Client> {
    if !c.daemon.older_than(env!("CARGO_PKG_VERSION")) || works(&c).await {
        return Ok(c);
    }
    let _pid = stopped(c, paths).await?;
    start_with(start, paths).await?;
    Ok(Client::dial(&paths.socket, CLIENT_NAME).await?)
}

/// Whether a task or Chef works now; a daemon that does not say counts as working.
async fn works(c: &Client) -> bool {
    let list = openchef_api::ListParams {
        active: true,
        limit: None,
    };
    let (Ok(tasks), Ok(chef)) = (c.list(&list).await, c.chef().await) else {
        return true;
    };
    let busy = |status: &str| {
        status
            .parse::<openchef_core::TaskStatus>()
            .map_or(true, openchef_core::TaskStatus::is_active)
    };
    chef.state == "thinking" || tasks.iter().any(|t| busy(&t.status))
}

async fn start(out: &mut dyn Write, paths: &Paths, json: bool) -> anyhow::Result<i32> {
    match Client::dial(&paths.socket, CLIENT_NAME).await {
        Ok(c) => {
            let info = c.daemon.clone();
            c.close();
            report(
                out,
                json,
                &info,
                &format!("daemon already running (pid {})", info.pid),
            )?;
            return Ok(exit::OK);
        }
        Err(openchef_api::Error::NotRunning) => {}
        Err(e) => return Err(e.into()),
    }
    let info = launch(paths).await?;
    report(
        out,
        json,
        &info,
        &format!("daemon started (pid {})", info.pid),
    )?;
    Ok(exit::OK)
}

async fn stop(out: &mut dyn Write, paths: &Paths, json: bool) -> anyhow::Result<i32> {
    let c = match Client::dial(&paths.socket, CLIENT_NAME).await {
        Ok(c) => c,
        Err(openchef_api::Error::NotRunning) => {
            report(out, json, &json!({"running": false}), "daemon not running")?;
            return Ok(exit::OK);
        }
        // Only a daemon that wrote no token is older than tokens. A token this client
        // cannot read or that the daemon refuses (an agent in the sandbox) keeps its
        // error: the tokens keep agents from controlling the daemon (D-048, #194). A
        // daemon of another version is asked before the token, and this client read
        // the token, so it is the user's: its error says to run this (#704).
        Err(
            refused @ (openchef_api::Error::OldDaemon { .. }
            | openchef_api::Error::VersionMismatch(_)),
        ) => {
            return stop_refusing(out, paths, json, &refused).await;
        }
        Err(e) => return Err(e.into()),
    };
    stop_through(out, paths, json, c).await
}

/// Asks the daemon on `c` to stop and waits until it has and another may start; answers
/// its pid.
async fn stopped(c: Client, paths: &Paths) -> anyhow::Result<u32> {
    let pid = c.daemon.pid;
    let closed = c.closed();
    c.stop().await?;
    let stopped = tokio::time::timeout(STOP_WAIT, async {
        closed.cancelled().await;
        // It closes its connections shortly before it lets go of the lock. Windows
        // cannot name the holder of a held lock, which is an error here.
        while !matches!(openchef_daemon::Lock::holder(&paths.lock), Ok(None)) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await;
    c.close();
    if stopped.is_err() {
        anyhow::bail!("daemon (pid {pid}) did not stop within {STOP_WAIT:?}");
    }
    Ok(pid)
}

async fn stop_through(
    out: &mut dyn Write,
    paths: &Paths,
    json: bool,
    c: Client,
) -> anyhow::Result<i32> {
    let pid = stopped(c, paths).await?;
    report(
        out,
        json,
        &json!({"running": false, "pid": pid}),
        &format!("daemon stopped (pid {pid})"),
    )?;
    Ok(exit::OK)
}

/// Stops a daemon that wrote no user token (#137): one from before tokens still takes
/// a connection without a token; otherwise the daemon holding the lock is asked to
/// stop by signal, and only when this user owns it.
async fn stop_refusing(
    out: &mut dyn Write,
    paths: &Paths,
    json: bool,
    refused: &openchef_api::Error,
) -> anyhow::Result<i32> {
    if let Ok(c) = Client::dial_without_token(&paths.socket, CLIENT_NAME).await {
        return stop_through(out, paths, json, c).await;
    }
    let pid = match openchef_daemon::Lock::holder(&paths.lock) {
        Ok(Some(pid)) => pid,
        Ok(None) => anyhow::bail!(
            "{refused}; and no daemon holds {}, so there is nothing to stop",
            paths.lock.display()
        ),
        Err(e) => anyhow::bail!(
            "{refused}; the daemon's pid cannot be read ({e}): stop the openchef process with your system's task manager"
        ),
    };
    if pid == std::process::id() {
        // Only a daemon run inside this process (tests) can be its own holder.
        anyhow::bail!("{refused}; the daemon runs in this process, so it is not signalled");
    }
    signal_stop(pid, refused)?;
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    while matches!(openchef_daemon::Lock::holder(&paths.lock), Ok(Some(_))) {
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("daemon (pid {pid}) did not stop within {STOP_WAIT:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    report(
        out,
        json,
        &json!({"running": false, "pid": pid}),
        &format!("daemon stopped (pid {pid}, by signal: it refused this client)"),
    )?;
    Ok(exit::OK)
}

/// Sends the daemon `pid` SIGTERM, which it handles like `daemon stop`.
#[cfg(unix)]
fn signal_stop(pid: u32, refused: &openchef_api::Error) -> anyhow::Result<()> {
    match openchef_procs::terminate_own(pid).context("stop the daemon by signal")? {
        openchef_procs::Terminate::Sent | openchef_procs::Terminate::NotRunning => Ok(()),
        openchef_procs::Terminate::OtherUser => anyhow::bail!(
            "{refused}; the daemon (pid {pid}) belongs to another user, so it was not signalled"
        ),
    }
}

/// Windows keeps the lock file unreadable while the daemon runs, so a pid is never
/// read there; this is not reached.
#[cfg(not(unix))]
fn signal_stop(pid: u32, refused: &openchef_api::Error) -> anyhow::Result<()> {
    anyhow::bail!("{refused}; stop the openchef process (pid {pid}) with Task Manager")
}

async fn status(out: &mut dyn Write, paths: &Paths, json: bool) -> anyhow::Result<i32> {
    let c = match Client::dial(&paths.socket, CLIENT_NAME).await {
        Ok(c) => c,
        Err(openchef_api::Error::NotRunning) => {
            report(out, json, &json!({"running": false}), "daemon not running")?;
            return Ok(exit::NOT_RUNNING);
        }
        Err(e) => return Err(e.into()),
    };
    let st = c.status().await;
    c.close();
    let st = st?;
    let up = (OffsetDateTime::now_utc() - st.started_at)
        .whole_seconds()
        .max(0);
    let text = format!(
        "daemon running (pid {}, version {}, up {})\nsocket {}",
        st.pid,
        st.daemon_version,
        uptime(up),
        st.socket.display()
    );
    report(out, json, &st, &text)?;
    Ok(exit::OK)
}

/// `1h2m3s`, like Go's rounded durations.
fn uptime(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    match (h, m) {
        (0, 0) => format!("{s}s"),
        (0, _) => format!("{m}m{s}s"),
        _ => format!("{h}h{m}m{s}s"),
    }
}

/// Prints `v` as pretty JSON or `text` as a line.
pub(crate) fn report(
    out: &mut dyn Write,
    json: bool,
    v: &impl Serialize,
    text: &str,
) -> anyhow::Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, v).context("encode result")?;
        writeln!(out)?;
    } else {
        writeln!(out, "{text}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn uptime() {
        assert_eq!(super::uptime(5), "5s");
        assert_eq!(super::uptime(65), "1m5s");
        assert_eq!(super::uptime(3725), "1h2m5s");
    }
}
