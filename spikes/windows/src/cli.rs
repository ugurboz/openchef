//! Part A: the agent CLIs on Windows.
//!
//! `cli <claude|codex|agy> turn [default]` — one turn through OpenChef's adapter
//!     (`default` uses the adapter's default binary name instead of the resolved `.exe`)
//! `cli <rt> resume`  — a turn, close, `Runtime::resume` in a new process, recall
//! `cli <rt> eof-idle|eof-mid` — close stdin idle / mid-turn, time the exit (raw protocol)
//! `cli where`        — install locations and state directories (A.1, A.5)

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use openchef_core::{Effort, PermissionMode};
use openchef_runtime::agy::{AgyOptions, AgyRuntime};
use openchef_runtime::claude::{ClaudeOptions, ClaudeRuntime};
use openchef_runtime::codex::{CodexOptions, CodexRuntime};
use openchef_runtime::{
    ApprovalRequest, Approver, ApproverError, BoxFuture, Decision, EventBody, Question, Runtime,
    Session, SessionSpec, TurnInput,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::bins;

/// Refuses every tool: these turns need none.
struct DenyAll;

impl Approver for DenyAll {
    fn approve(&self, r: ApprovalRequest, _c: CancellationToken) -> BoxFuture<'static, Result<Decision, ApproverError>> {
        println!("  approval asked: {} {:?} -> deny", r.tool, r.command);
        Box::pin(async { Ok(Decision::deny("not in this spike")) })
    }
    fn answer(&self, _q: Question, _c: CancellationToken) -> BoxFuture<'static, Result<String, ApproverError>> {
        Box::pin(async { Ok("no".to_owned()) })
    }
}

fn model(rt: &str) -> &'static str {
    match rt {
        "claude" => "haiku",
        "codex" => "gpt-6-luna",
        _ => "gemini-3.8-flash",
    }
}

fn spec(rt: &str, ws: PathBuf) -> SessionSpec {
    let log = ws.with_file_name(format!("{rt}-raw.jsonl"));
    println!("  raw log: {}", log.display());
    SessionSpec {
        dir: ws,
        model: Some(model(rt).into()),
        effort: Some(Effort::Low),
        mode: PermissionMode::Manual,
        deny_rules: Vec::new(),
        ask_rules: Vec::new(),
        web_access: false,
        env: std::env::vars().collect(),
        approver: Arc::new(DenyAll),
        ask_user: None,
        log_path: Some(log),
        on_spawn: None,
        confine: None,
    }
}

/// Runs one turn and returns its final text.
async fn turn<S: Session>(s: &mut S, text: &str) -> String {
    let t0 = Instant::now();
    let mut rx = match s.turn(TurnInput::text(text), CancellationToken::new()).await {
        Ok(rx) => rx,
        Err(e) => return format!("TURN ERROR: {e}"),
    };
    let mut n = 0;
    while let Some(ev) = rx.recv().await {
        n += 1;
        match ev.body {
            EventBody::TurnCompleted(r) => {
                println!(
                    "  completed in {:.1}s, {n} events, usage in={} out={}, models {:?}",
                    t0.elapsed().as_secs_f64(),
                    r.usage.input_tokens,
                    r.usage.output_tokens,
                    r.models
                );
                return r.final_text;
            }
            EventBody::TurnFailed(f) => return format!("FAILED {:?}: {}", f.kind, f.message),
            EventBody::Text(_) | EventBody::ToolCall(_) | EventBody::ToolResult(_) | EventBody::Quota(_) => {}
        }
    }
    "STREAM ENDED WITHOUT A TERMINAL EVENT".into()
}

macro_rules! with_runtime {
    ($rt:expr, $default:expr, |$r:ident| $body:expr) => {
        match $rt {
            "claude" => {
                let $r = ClaudeRuntime::new(ClaudeOptions {
                    binary: if $default { "claude".into() } else { bins::native("claude").expect("claude") },
                    ..ClaudeOptions::default()
                });
                $body
            }
            "codex" => {
                let $r = CodexRuntime::new(CodexOptions {
                    binary: if $default { "codex".into() } else { bins::native("codex").expect("codex") },
                    ..CodexOptions::default()
                });
                $body
            }
            "agy" => {
                let $r = AgyRuntime::new(AgyOptions {
                    binary: if $default { "agy".into() } else { bins::native("agy").expect("agy") },
                    cli_dir_name: "openchef-spike".into(),
                    ..AgyOptions::default()
                });
                $body
            }
            other => panic!("unknown runtime {other}"),
        }
    };
}

async fn one_turn<R: Runtime>(r: R, rt: &str) {
    let ws = bins::workspace(&format!("a-{rt}"));
    let t0 = Instant::now();
    let mut s = match r.open(spec(rt, ws)).await {
        Ok(s) => s,
        Err(e) => {
            println!("RESULT open failed after {:.1}s: {e}", t0.elapsed().as_secs_f64());
            return;
        }
    };
    println!("  opened in {:.1}s, session {}", t0.elapsed().as_secs_f64(), s.session_ref().id);
    let text = turn(&mut s, "Reply with exactly the word PONG and nothing else.").await;
    println!("RESULT final text: {text:?}");
    let t1 = Instant::now();
    let closed = s.close().await;
    println!("  close: {closed:?} in {:?}", t1.elapsed());
}

async fn resume<R: Runtime>(r: R, rt: &str) {
    let ws = bins::workspace(&format!("a-{rt}-resume"));
    let mut s = match r.open(spec(rt, ws.clone())).await {
        Ok(s) => s,
        Err(e) => return println!("RESULT open failed: {e}"),
    };
    let first = turn(&mut s, "Remember the code word HERON-7 for later. Reply with OK only.").await;
    println!("  first turn: {first:?}");
    let sref = s.session_ref().clone();
    let closed = s.close().await;
    println!("  closed ({closed:?}); resuming {} in a new process", sref.id);
    let mut s2 = match r.resume(sref, spec(rt, ws)).await {
        Ok(s) => s,
        Err(e) => return println!("RESULT resume failed: {e}"),
    };
    let text = turn(&mut s2, "What was the code word I asked you to remember? Reply with the code word only.").await;
    println!("RESULT recalled: {text:?} -> {}", if text.contains("HERON") { "resume works" } else { "NOT recalled" });
    let _ = s2.close().await;
}

/// A child with piped stdio and a thread that timestamps its stdout lines.
struct Raw {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    lines: mpsc::Receiver<(Instant, String)>,
}

impl Raw {
    fn start(exe: PathBuf, args: &[&str], ws: &std::path::Path) -> Self {
        let mut child = Command::new(exe)
            .args(args)
            .current_dir(ws)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(std::fs::File::create(ws.with_file_name("raw-stderr.txt")).map_or(Stdio::null(), Stdio::from))
            .spawn()
            .expect("spawn");
        let stdin = child.stdin.take();
        let out = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send((Instant::now(), line)).is_err() {
                    break;
                }
            }
        });
        Self { child, stdin, lines: rx }
    }

    fn send(&mut self, v: &Value) {
        let w = self.stdin.as_mut().expect("stdin open");
        writeln!(w, "{v}").expect("write");
        w.flush().expect("flush");
    }

    /// Waits for a stdout line containing `needle`.
    fn wait_for(&self, needle: &str, secs: u64) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok((_, l)) if std::env::var_os("SPIKE_TRACE").is_some() && !l.contains(needle) => {
                    println!("  < {}", l.chars().take(300).collect::<String>());
                }
                Ok((_, l)) if l.contains(needle) => return Some(l),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
        None
    }

    /// Closes stdin and times the exit; reports lines that arrived afterwards.
    fn close_and_time(mut self, label: &str) {
        if let Ok(Some(st)) = self.child.try_wait() {
            println!("RESULT {label}: INVALID, the process had already exited ({st}) before stdin EOF");
            return;
        }
        let t0 = Instant::now();
        drop(self.stdin.take());
        let deadline = t0 + Duration::from_secs(60);
        let status = loop {
            if let Ok(Some(st)) = self.child.try_wait() {
                break Some(st);
            }
            if Instant::now() > deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let after: Vec<String> = self.lines.try_iter().filter(|(t, _)| *t >= t0).map(|(_, l)| l).collect();
        let result_after = after.iter().any(|l| l.contains("\"type\":\"result\"") || l.contains("turn/completed"));
        match status {
            Some(st) => println!(
                "RESULT {label}: exited {:.0} ms after stdin EOF ({st}); {} lines after EOF, turn result after EOF: {result_after}",
                t0.elapsed().as_secs_f64() * 1000.0,
                after.len()
            ),
            None => {
                println!("RESULT {label}: did NOT exit within 60 s of stdin EOF");
                let _ = self.child.kill();
            }
        }
    }
}

fn eof(rt: &str, mid: bool) {
    let ws = bins::workspace(&format!("a-{rt}-eof"));
    let exe = bins::native(rt).expect("binary");
    let label = if mid { "mid-turn" } else { "idle" };
    let long = "Do not use any tools. Type the numbers from 1 to 400 in words yourself, one per line, nothing else.";
    match rt {
        "claude" => {
            let mut r = Raw::start(exe, &[
                "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
                "--include-partial-messages", "--model", "haiku", "--effort", "low",
            ], &ws);
            if mid {
                r.send(&json!({"type":"user","message":{"role":"user","content": long}}));
                let got = r.wait_for("stream_event", 60);
                println!("  streaming: {}", got.is_some());
            } else {
                std::thread::sleep(Duration::from_secs(2));
            }
            r.close_and_time(label);
        }
        "codex" => {
            let mut r = Raw::start(exe, &["app-server"], &ws);
            r.send(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"openchef-spike","version":"0"}}}));
            println!("  initialize: {}", r.wait_for("\"id\":1", 30).is_some());
            r.send(&json!({"jsonrpc":"2.0","method":"initialized"}));
            if mid {
                r.send(&json!({"jsonrpc":"2.0","id":2,"method":"thread/start","params":{
                    "cwd": ws, "model": "gpt-6-luna", "approvalPolicy": "never", "sandbox": "read-only"}}));
                let t = r.wait_for("\"id\":2", 60).unwrap_or_default();
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                let tid = v["result"]["thread"]["id"].as_str().unwrap_or_default().to_owned();
                println!("  thread: {tid}");
                r.send(&json!({"jsonrpc":"2.0","id":3,"method":"turn/start","params":{
                    "threadId": tid, "input": [{"type":"text","text": long}], "effort": "low"}}));
                println!("  streaming: {}", r.wait_for("delta", 60).is_some());
            }
            r.close_and_time(label);
        }
        "agy" => {
            let mut r = Raw::start(exe, &[
                "acp", "--sandbox", "--disable-telemetry", "--include-default-customizations=false",
                "--cli_dir_name", "openchef-spike",
            ], &ws);
            r.send(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}}));
            println!("  initialize: {}", r.wait_for("\"id\":1", 60).is_some());
            if mid {
                r.send(&json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd": ws, "mcpServers": []}}));
                let t = r.wait_for("\"id\":2", 90).unwrap_or_default();
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                let sid = v["result"]["sessionId"].as_str().unwrap_or_default().to_owned();
                println!("  session: {sid}");
                r.send(&json!({"jsonrpc":"2.0","id":3,"method":"session/set_config_option","params":{
                    "sessionId": sid, "configId": "model", "value": "gemini-3.8-flash"}}));
                let _ = r.wait_for("\"id\":3", 30);
                r.send(&json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{
                    "sessionId": sid, "prompt": [{"type":"text","text": long}]}}));
                let t = Instant::now();
                let got = r.wait_for("agent_message_chunk", 90);
                println!("  streaming: {} after {:.1}s", got.is_some(), t.elapsed().as_secs_f64());
            }
            r.close_and_time(label);
        }
        other => panic!("unknown runtime {other}"),
    }
}

fn where_() {
    for name in ["claude", "codex", "agy", "node", "git", "bash"] {
        println!("{name}: PATH matches {:?}; native start target {:?}", bins::which_all(name), bins::native(name));
    }
    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default());
    let appdata = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default());
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default());
    for p in [
        home.join(".claude"),
        home.join(".claude.json"),
        home.join(".claude").join(".credentials.json"),
        appdata.join("Claude"),
        home.join(".codex"),
        home.join(".codex").join("auth.json"),
        home.join(".gemini"),
        home.join(".gemini").join("oauth_creds.json"),
        home.join(".gemini").join("antigravity-cli"),
        local.join("agy"),
    ] {
        println!("{:<60} exists={}", p.display(), p.exists());
    }
    let out = Command::new("cmdkey").arg("/list").output().map(|o| o.stdout).unwrap_or_default();
    let text = String::from_utf8_lossy(&out);
    for l in text.lines().filter(|l| {
        let l = l.to_lowercase();
        l.contains("target") && (l.contains("claude") || l.contains("codex") || l.contains("openai") || l.contains("anthropic") || l.contains("gemini") || l.contains("antigravity") || l.contains("google"))
    }) {
        println!("Credential Manager: {}", l.trim());
    }
}

pub fn run(rest: &[String]) {
    let rt = rest[0].as_str();
    if rt == "where" {
        return where_();
    }
    let what = rest.get(1).map_or("turn", String::as_str);
    let default = rest.get(2).is_some_and(|a| a == "default");
    match what {
        "eof-idle" => eof(rt, false),
        "eof-mid" => eof(rt, true),
        "turn" | "resume" => {
            let rtm = tokio::runtime::Runtime::new().expect("tokio");
            rtm.block_on(async {
                with_runtime!(rt, default, |r| {
                    if what == "turn" { one_turn(r, rt).await } else { resume(r, rt).await }
                })
            });
        }
        other => panic!("unknown cli experiment {other}"),
    }
}
