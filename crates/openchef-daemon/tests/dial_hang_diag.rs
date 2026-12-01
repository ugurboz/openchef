//! DIAGNOSTIC ONLY, never merged: reproduces the macOS hang seen in `kill_the_daemon`
//! (a dial right after `start_detached` never gets its `initialize` answer) and, when
//! it happens, dumps the hung daemon's threads.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm,
    clippy::print_stderr
)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use openchef_api::Client;
use openchef_config::Paths;
use openchef_daemon::{Detached, start_detached};

const WORKERS: usize = 8;
const ROUNDS: usize = 40;

fn dump_threads(pid: u32) -> String {
    #[cfg(target_os = "macos")]
    let out = std::process::Command::new("sample")
        .args([&pid.to_string(), "2", "-mayDie"])
        .output();
    #[cfg(target_os = "linux")]
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!(
            "for t in /proc/{pid}/task/*; do echo \"$t $(cat $t/comm) $(cat $t/wchan) $(cut -d' ' -f3 $t/stat)\"; cat $t/stack 2>/dev/null; done"
        ))
        .output();
    #[cfg(windows)]
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/V"])
        .output();
    match out {
        Ok(o) => format!(
            "{}\n{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        ),
        Err(e) => format!("cannot dump threads: {e}"),
    }
}

async fn one_round(worker: usize, round: usize, hangs: &AtomicUsize) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::in_home(&dir.path().join("h")).unwrap();
    let d = Detached {
        exe: PathBuf::from(env!("CARGO_BIN_EXE_e2e-helper")),
        args: vec![
            paths.home.clone().into_os_string(),
            dir.path().join("go.flag").into_os_string(),
        ],
        env: None,
        log_path: paths.logs.join("daemon.log"),
        socket: paths.socket.clone(),
        timeout: Duration::from_secs(20),
    };
    let info = start_detached(&d).await.unwrap();
    let limit = Duration::from_secs(20);
    match tokio::time::timeout(limit, Client::dial(&paths.socket, "diag")).await {
        Ok(Ok(c)) => {
            drop(tokio::time::timeout(limit, c.stop()).await);
            c.close();
        }
        Ok(Err(e)) => panic!("worker {worker} round {round}: dial failed: {e}"),
        Err(_) => {
            hangs.fetch_add(1, Ordering::SeqCst);
            let threads = dump_threads(info.pid);
            // Does the daemon answer a fresh connection now?
            let again = tokio::time::timeout(
                Duration::from_secs(5),
                Client::dial(&paths.socket, "diag-again"),
            )
            .await;
            let log = std::fs::read_to_string(paths.logs.join("daemon.log")).unwrap_or_default();
            eprintln!(
                "=== HANG worker {worker} round {round} pid {}\n--- second dial: {}\n--- daemon log:\n{log}\n--- threads:\n{threads}\n=== END HANG",
                info.pid,
                match &again {
                    Ok(Ok(_)) => "answered".to_owned(),
                    Ok(Err(e)) => format!("error {e}"),
                    Err(_) => "hung too".to_owned(),
                }
            );
            #[cfg(unix)]
            drop(
                std::process::Command::new("kill")
                    .args(["-KILL", &info.pid.to_string()])
                    .status(),
            );
            #[cfg(windows)]
            drop(
                std::process::Command::new("taskkill")
                    .args(["/F", "/PID", &info.pid.to_string()])
                    .status(),
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dial_right_after_start_never_hangs() {
    let hangs = Arc::new(AtomicUsize::new(0));
    let mut tasks = Vec::new();
    for worker in 0..WORKERS {
        let hangs = Arc::clone(&hangs);
        tasks.push(tokio::spawn(async move {
            for round in 0..ROUNDS {
                one_round(worker, round, &hangs).await;
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let n = hangs.load(Ordering::SeqCst);
    assert_eq!(n, 0, "{n} of {} dials hung", WORKERS * ROUNDS);
}
