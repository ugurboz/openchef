//! Ported from `internal/e2e/kill_test.go`: R3's exit criterion (§19). A task survives
//! its daemon being killed mid-turn, no agent process outlives the dead daemon, and the
//! restarted daemon finishes the task in the same conversation.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use openchef_api::{Client, InitializeResult, METHOD_TEST_START, StartParams, TaskWire, finished};
use openchef_config::Paths;
use openchef_core::TaskId;
use openchef_daemon::{Detached, Lock, start_detached};
use openchef_procs::{Identity, alive, start_token};
use openchef_store::Store;

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn wait_until(what: &str, limit: Duration, mut cond: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !cond().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Bounds one call to the daemon: a hang fails the test with the daemon's log and its
/// threads' stacks instead of stalling it until the runner kills it without a trace.
/// (The 20 s dial hangs on macOS, #103 and #189, were probes accepted by a killed
/// daemon that had not finished dying; see [`wait_for_death`].)
async fn bounded<T>(paths: &Paths, what: &str, f: impl std::future::Future<Output = T>) -> T {
    match tokio::time::timeout(Duration::from_secs(20), f).await {
        Ok(v) => v,
        Err(elapsed) => panic!(
            "{what} did not answer in 20 s ({elapsed})\ndaemon log:\n{}\ndaemon threads:\n{}\nthis test's threads:\n{}",
            daemon_log(paths),
            daemon_threads(paths),
            threads(std::process::id())
        ),
    }
}

/// The running daemon's thread stacks, found by the pid its lock file records.
fn daemon_threads(paths: &Paths) -> String {
    let Some(pid) = std::fs::read_to_string(&paths.lock)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
    else {
        return "no pid in the lock file".to_owned();
    };
    threads(pid)
}

/// The thread stacks of `pid`: `sample` on macOS, `/proc` on Linux, the process line on
/// Windows. The macOS runner refuses `sample` without root (#189), so it is retried
/// through passwordless `sudo`, which CI runners have.
fn threads(pid: u32) -> String {
    #[cfg(target_os = "macos")]
    let out = {
        let sample = |sudo: bool| {
            let mut cmd = std::process::Command::new(if sudo { "sudo" } else { "sample" });
            if sudo {
                cmd.args(["-n", "sample"]);
            }
            cmd.args([&pid.to_string(), "2", "-mayDie"]).output()
        };
        match sample(false) {
            // It may say "try running with `sudo`" and still exit 0.
            Ok(o) if o.status.success() && !String::from_utf8_lossy(&o.stderr).contains("sudo") => {
                Ok(o)
            }
            _ => sample(true),
        }
    };
    #[cfg(target_os = "linux")]
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "for t in /proc/{pid}/task/*; do echo \"$t $(cat $t/comm) $(cat $t/wchan)\"; \
             cat $t/stack 2>/dev/null; done"
        ))
        .output();
    #[cfg(windows)]
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/V"])
        .output();
    match out {
        Ok(o) => format!(
            "pid {pid}\n{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => format!("pid {pid}: cannot list its threads: {e}"),
    }
}

fn daemon_log(paths: &Paths) -> String {
    std::fs::read_to_string(paths.logs.join("daemon.log")).unwrap_or_default()
}

async fn start_daemon(paths: &Paths, flag: &Path, stubborn: bool) -> InitializeResult {
    let mut args = vec![paths.home.clone().into_os_string(), flag.into()];
    if stubborn {
        args.push("stubborn".into());
    }
    let d = Detached {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_e2e-helper")),
        args,
        env: None,
        log_path: paths.logs.join("daemon.log"),
        socket: paths.socket.clone(),
        timeout: Duration::from_secs(20),
    };
    match start_detached(&d).await {
        Ok(info) => info,
        Err(e) => panic!("start daemon: {e}\n{}", daemon_log(paths)),
    }
}

/// The identities of every recorded agent process of the task.
async fn agent_processes(paths: &Paths, id: &TaskId) -> Vec<Identity> {
    let store = Store::open(&paths.state).await.unwrap();
    let sessions = store.task_sessions(id, false).await.unwrap();
    store.close().await.unwrap();
    sessions
        .iter()
        .filter(|s| s.pid != 0)
        .map(|s| Identity {
            pid: s.pid,
            start_token: s.start_token,
        })
        .collect()
}

/// The stubborn agent's child, from the file the agent writes into the home.
async fn grandchild(paths: &Paths) -> Identity {
    let file = paths.home.join("grandchild.pid");
    let mut found = None;
    wait_until(
        "the grandchild pid file",
        Duration::from_secs(10),
        async || {
            let Ok(raw) = std::fs::read_to_string(&file) else {
                return false;
            };
            let Ok(pid) = raw.trim().parse::<u32>() else {
                return false;
            };
            let Ok(token) = start_token(pid) else {
                return false;
            };
            found = Some(Identity {
                pid,
                start_token: token,
            });
            true
        },
    )
    .await;
    found.unwrap()
}

fn is_alive(id: &Identity) -> bool {
    alive(id).unwrap_or(false)
}

/// Stops any daemon still serving the home, whatever the test's outcome.
struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let socket = self.0.clone();
        let stopped = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                // Bounded: a hung daemon must not hang the test after it failed.
                let limit = Duration::from_secs(10);
                if let Ok(Ok(c)) =
                    tokio::time::timeout(limit, Client::dial(&socket, "cleanup")).await
                {
                    let _stopped = tokio::time::timeout(limit, c.stop()).await;
                    c.close();
                }
            });
        });
        let _joined = stopped.join();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_the_daemon() {
    kill_the_daemon_with(false).await;
}

/// The agent ignores SIGTERM and stdin EOF and has a grandchild. On Unix it survives its
/// daemon, and the restarted daemon's sweep (§5.3 step 2) must kill both before
/// resuming. On Windows the Job Object (`KILL_ON_JOB_CLOSE`) kills both with the daemon,
/// so nothing is left for a sweep.
#[tokio::test(flavor = "multi_thread")]
async fn kill_the_daemon_stubborn_agent() {
    kill_the_daemon_with(true).await;
}

/// Kills `pid` with no graceful shutdown of any kind.
fn hard_kill(pid: u32) {
    #[cfg(unix)]
    let status = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    #[cfg(windows)]
    let status = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .status();
    assert!(status.unwrap().success(), "kill the daemon");
}

async fn kill_the_daemon_with(stubborn: bool) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_home(&dir.path().join("h")).unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "t@example.com"],
        &["commit", "--quiet", "--allow-empty", "-m", "initial"],
    ] {
        git(&repo, args);
    }
    let flag = dir.path().join("go.flag");

    let first = start_daemon(&paths, &flag, stubborn).await;
    let _cleanup = Cleanup(paths.socket.clone());
    let c = bounded(&paths, "dial", Client::dial(&paths.socket, "e2e"))
        .await
        .unwrap();
    let params = StartParams {
        prompt: "write done.txt".into(),
        dir: repo.to_string_lossy().into_owned(),
        ..StartParams::default()
    };
    let t: TaskWire = bounded(&paths, "test/start", c.call(METHOD_TEST_START, &params))
        .await
        .unwrap();
    let id: TaskId = t.id.parse().unwrap();
    let mut agents = Vec::new();
    wait_until("the agent process", Duration::from_secs(20), async || {
        agents = bounded(&paths, "the store", agent_processes(&paths, &id)).await;
        agents.first().is_some_and(is_alive)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await; // let the turn start
    c.close();
    // Read before the kill: on Windows the grandchild dies with the daemon.
    let stubborn_child = if stubborn {
        Some(grandchild(&paths).await)
    } else {
        None
    };

    let daemon = Identity {
        pid: first.pid,
        start_token: start_token(first.pid).unwrap(),
    };
    hard_kill(first.pid);
    wait_for_death(&paths, &daemon).await;
    let child = after_kill(&agents[0], stubborn_child).await;

    std::fs::write(&flag, "").unwrap();
    let second = start_daemon(&paths, &flag, stubborn).await;
    assert_ne!(second.pid, first.pid, "same daemon pid");
    if let Some(g) = child {
        wait_until(
            "the sweep to kill the leftover agent and its child",
            Duration::from_secs(10),
            async || !is_alive(&agents[0]) && !is_alive(&g),
        )
        .await;
        let log = daemon_log(&paths);
        assert!(
            log.contains("killed processes left by a previous daemon"),
            "the second daemon did not report its sweep:\n{log}"
        );
    }
    assert_finished_in_same_conversation(&paths, &id).await;
}

/// Waits until the killed daemon is gone: its process has exited, its lock is free, and
/// its socket refuses. A killed process is not gone at once. It closes its descriptors
/// one by one, and on the macOS runner under stress closing a written file can stall
/// for over 20 s (#189). Until then a restart fails with "another OpenChef daemon is
/// running", and a dial may be accepted by the dying daemon's listener and never
/// answered, so the socket is probed only once the lock is free.
async fn wait_for_death(paths: &Paths, daemon: &Identity) {
    // A hang guard only: the wait ends on the event; the stall above can be long.
    const LIMIT: Duration = Duration::from_secs(60);
    let deadline = Instant::now() + LIMIT;
    loop {
        let gone = !is_alive(daemon) && matches!(Lock::holder(&paths.lock), Ok(None));
        if gone
            && matches!(
                bounded(paths, "dial", Client::dial(&paths.socket, "probe")).await,
                Err(openchef_api::Error::NotRunning)
            )
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the killed daemon is not gone after {LIMIT:?}: alive {}, lock holder {:?}\n{}",
            is_alive(daemon),
            Lock::holder(&paths.lock),
            process_state(daemon.pid)
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// The kernel's view of `pid`: `ps` state and wait channel on Unix (`E`: exiting, `Z`:
/// zombie), the process line on Windows.
#[cfg(unix)]
fn process_state(pid: u32) -> String {
    match std::process::Command::new("ps")
        .args(["-o", "pid,stat,wchan,command", "-p", &pid.to_string()])
        .output()
    {
        Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
        Err(e) => format!("pid {pid}: {e}"),
    }
}

#[cfg(windows)]
fn process_state(pid: u32) -> String {
    threads(pid)
}

/// Unix: a stubborn agent and its grandchild survive the daemon, which is the point of
/// that variant; they are returned for the sweep check. A polite agent dies with its
/// daemon (parent-death signal on Linux, stdin EOF on macOS) before any new daemon could
/// sweep it.
#[cfg(unix)]
async fn after_kill(agent: &Identity, stubborn: Option<Identity>) -> Option<Identity> {
    if let Some(g) = stubborn {
        tokio::time::sleep(Duration::from_secs(1)).await;
        for p in [agent, &g] {
            assert!(
                is_alive(p),
                "stubborn process {} died with the daemon; the test proves nothing",
                p.pid
            );
        }
        return Some(g);
    }
    wait_until(
        "the orphaned agent to exit",
        Duration::from_secs(10),
        async || !is_alive(agent),
    )
    .await;
    None
}

/// Windows: the daemon's Job Object kills the agent, stubborn or not, and the
/// stubborn agent's grandchild with it; nothing is left for the restarted daemon.
#[cfg(windows)]
async fn after_kill(agent: &Identity, stubborn: Option<Identity>) -> Option<Identity> {
    wait_until(
        "the job to kill the agent and its children",
        Duration::from_secs(10),
        async || !is_alive(agent) && stubborn.as_ref().is_none_or(|g| !is_alive(g)),
    )
    .await;
    None
}

/// The restarted daemon finishes the task with the same attempt, the resumed turn
/// carries the recovery note, and no agent process is left.
async fn assert_finished_in_same_conversation(paths: &Paths, id: &TaskId) {
    let t = id.to_string();
    let c2 = bounded(paths, "dial", Client::dial(&paths.socket, "e2e"))
        .await
        .unwrap();
    let mut detail = None;
    wait_until(
        "the task to finish after the restart",
        Duration::from_secs(30),
        async || match bounded(paths, "task/get", c2.get(&t)).await {
            Ok(d) if finished(&d.task.status) => {
                detail = Some(d);
                true
            }
            _ => false,
        },
    )
    .await;
    let d = detail.unwrap();
    assert_eq!(d.task.status, "done", "task: {:?}", d.task.reason);
    let commit = d.steps[0].commit.clone().unwrap_or_default();
    assert!(
        d.attempts.len() == 1 && !commit.is_empty(),
        "detail {d:?}; the same attempt must finish"
    );
    let worktree = d.task.worktree.clone().unwrap();
    let out = std::process::Command::new("git")
        .args(["-C", &worktree, "show", &format!("{commit}:done.txt")])
        .output()
        .unwrap();
    let done = String::from_utf8_lossy(&out.stdout);
    assert!(
        done.starts_with("The orchestrator restarted during your last turn"),
        "done.txt {done:?}; the resumed turn must carry the recovery note"
    );
    for p in agent_processes(paths, id).await {
        assert!(
            !is_alive(&p),
            "agent process {} still alive after the task finished",
            p.pid
        );
    }
    c2.stop().await.unwrap();
    c2.close();
}
