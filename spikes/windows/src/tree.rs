//! Part B: an agent CLI and the command it runs, inside a Job Object, then killed.
//!
//! `tree <target> close`    — the harness closes its job handle.
//! `tree <target> taskkill` — a child harness owns the job; `taskkill /F` kills it.
//!
//! Each run waits until `PING.EXE` (from `ping -t localhost`) is a descendant of the
//! target, records the tree and the job's member list (a descendant that is not a
//! member broke away, Part B.7), kills, then checks every recorded pid.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::bins;
use crate::job::{self, Job};

const PROMPT: &str = "Run exactly this shell command and wait for it to finish: \
    ping -t localhost";

/// The command line that makes `target` start `ping -t localhost`.
fn command(target: &str, ws: &std::path::Path) -> Command {
    let mut c = match target {
        "ping" => {
            let mut c = Command::new("cmd.exe");
            c.args(["/c", "ping -t localhost"]);
            c
        }
        "claude" => {
            let mut c = Command::new(bins::native("claude").expect("claude not found"));
            c.args(["-p", PROMPT, "--model", "haiku", "--effort", "low"]);
            c.args(["--dangerously-skip-permissions", "--output-format", "stream-json"]);
            c.arg("--verbose");
            c
        }
        "codex" => {
            let mut c = Command::new(bins::native("codex").expect("codex not found"));
            c.args(["exec", "--skip-git-repo-check", "-m", "gpt-6-luna"]);
            c.args(["-c", "model_reasoning_effort=\"low\""]);
            c.args(["--dangerously-bypass-approvals-and-sandbox", PROMPT]);
            c
        }
        "agy" => {
            let mut c = Command::new(bins::native("agy").expect("agy not found"));
            // Gemini refuses to start an endless `ping -t`; a 10-minute ping is the same test.
            let prompt = "Run this shell command and wait for it to finish: ping -n 600 localhost";
            c.args(["-p", prompt, "--model", "gemini-3.8-flash-low"]);
            c.arg("--dangerously-skip-permissions");
            c
        }
        other => panic!("unknown target {other}"),
    };
    let log = ws.with_file_name(format!("tree-{target}-out.txt"));
    let out = std::fs::File::create(&log).expect("log");
    let err = out.try_clone().expect("log");
    c.current_dir(ws).stdin(Stdio::null()).stdout(out).stderr(err);
    c
}

/// Starts `target` in `job` and waits for PING.EXE in its tree. Returns the tree pids.
fn start_and_wait(job: &Job, target: &str, wait: Duration) -> (std::process::Child, Vec<job::Proc>) {
    let ws = bins::workspace(&format!("tree-{target}"));
    let mut child = job
        .spawn(&mut command(target, &ws))
        .unwrap_or_else(|e| panic!("spawn {target}: {e}"));
    let t0 = Instant::now();
    loop {
        if let Ok(Some(st)) = child.try_wait() {
            println!("{target} exited early ({st}); output in {}", ws.with_file_name(format!("tree-{target}-out.txt")).display());
            return (child, Vec::new());
        }
        let snap = job::snapshot().expect("snapshot");
        let tree = job::tree(child.id(), &snap);
        if tree.iter().any(|p| p.exe.eq_ignore_ascii_case("PING.EXE")) {
            println!("ping appeared after {:.1}s", t0.elapsed().as_secs_f64());
            return (child, tree);
        }
        if t0.elapsed() > wait {
            println!("NO ping after {}s; tree:", wait.as_secs());
            for p in &tree {
                println!("  {:>6} <- {:>6} {}", p.pid, p.ppid, p.exe);
            }
            return (child, tree);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn report(job: &Job, tree: &[job::Proc]) {
    let members = job.pids().unwrap_or_default();
    println!("tree ({} processes):", tree.len());
    for p in tree {
        let tag = if members.contains(&p.pid) { "in job" } else { "BROKE AWAY" };
        println!("  {:>6} <- {:>6} {:<28} {tag}", p.pid, p.ppid, p.exe);
    }
    println!("job members: {members:?}");
}

fn survivors(tree: &[job::Proc]) -> Vec<job::Proc> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left: Vec<_> = tree.iter().filter(|p| job::alive(p.pid)).cloned().collect();
        if left.is_empty() || Instant::now() > deadline {
            return left;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn verdict(tree: &[job::Proc], t0: Instant) {
    let left = survivors(tree);
    if left.is_empty() {
        println!(
            "RESULT: all {} processes gone {:.0} ms after the kill",
            tree.len(),
            t0.elapsed().as_secs_f64() * 1000.0
        );
    } else {
        println!("RESULT: SURVIVORS after 5 s:");
        for p in left {
            println!("  {:>6} {}", p.pid, p.exe);
        }
    }
}

pub fn run(target: &str, how: &str) {
    match how {
        "close" => {
            let job = Job::new().expect("job");
            let (_child, tree) = start_and_wait(&job, target, Duration::from_secs(120));
            report(&job, &tree);
            let t0 = Instant::now();
            drop(job);
            println!("closed the job handle");
            verdict(&tree, t0);
        }
        "taskkill" => {
            let pids_file = std::env::temp_dir().join(format!("oc-s3-tree-{target}.txt"));
            let _ = std::fs::remove_file(&pids_file);
            let me = std::env::current_exe().expect("exe");
            let mut inner = Command::new(me)
                .args(["tree-inner", target])
                .arg(&pids_file)
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn inner");
            let t0 = Instant::now();
            while !pids_file.exists() && t0.elapsed() < Duration::from_secs(150) {
                std::thread::sleep(Duration::from_millis(300));
            }
            let text = std::fs::read_to_string(&pids_file).unwrap_or_default();
            let tree: Vec<job::Proc> = text
                .lines()
                .filter_map(|l| {
                    let mut it = l.splitn(3, ' ');
                    Some(job::Proc {
                        pid: it.next()?.parse().ok()?,
                        ppid: it.next()?.parse().ok()?,
                        exe: it.next()?.to_owned(),
                    })
                })
                .collect();
            let t1 = Instant::now();
            let out = Command::new("taskkill")
                .args(["/F", "/PID", &inner.id().to_string()])
                .output()
                .expect("taskkill");
            println!("taskkill: {}", String::from_utf8_lossy(&out.stdout).trim());
            let _ = inner.wait();
            verdict(&tree, t1);
        }
        other => panic!("unknown kill mode {other} (close|taskkill)"),
    }
}

/// The child harness of `taskkill` mode: owns the job, writes the tree, waits forever.
pub fn inner(target: &str, pids_file: PathBuf) {
    let job = Job::new().expect("job");
    let (_child, tree) = start_and_wait(&job, target, Duration::from_secs(120));
    report(&job, &tree);
    let lines: String = tree
        .iter()
        .map(|p| format!("{} {} {}\n", p.pid, p.ppid, p.exe))
        .collect();
    std::fs::write(&pids_file, lines).expect("write pids");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}
