//! The usage probes: each CLI is asked for its account's limits with a command of its own
//! (§10.1, §10.2, D-128). The CLI uses its own login; OpenChef never reads, keeps or sends
//! one, and calls no provider itself.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use openchef_runtime::BoxFuture;
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, OffsetDateTime, Time};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::probe::{Fetcher, Prober};
use crate::state::{Observation, Source, Window, canonical, clamp};

const FIVE_HOURS: Duration = Duration::from_hours(5);
const SEVEN_DAYS: Duration = Duration::from_hours(7 * 24);
/// Claude Code and Codex answer in 1 to 6 s here; `agy usage` starts its language server
/// first: 7 to 11 s.
const TIMEOUT: Duration = Duration::from_secs(40);

/// Claude Code's `/usage`, printed without a model call (no tokens); no hooks, plugins,
/// MCP servers or transcript of the user's.
const CLAUDE_ARGS: &[&str] = &[
    "-p",
    "/usage",
    "--output-format",
    "json",
    "--restricted",
    "--strict-mcp-config",
    "--no-session-persistence",
];

/// The app-server calls that read Codex's limits, one JSON-RPC message a line; the last
/// one's id is [`CODEX_ANSWER`].
const CODEX_CALLS: &str = concat!(
    r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"openchef","title":"OpenChef","version":""#,
    env!("CARGO_PKG_VERSION"),
    r#""}}}"#,
    "\n",
    r#"{"method":"initialized"}"#,
    "\n",
    r#"{"id":2,"method":"account/rateLimits/read"}"#,
    "\n",
);
const CODEX_ANSWER: u64 = 2;

/// Claude Code's limits, asked with its own `/usage` command in `env` (without API keys,
/// which would show an API account instead of the plan).
pub fn claude_probe(pool: impl Into<String>, env: Vec<(String, String)>) -> Prober {
    let ask = Ask {
        env: Some(env),
        ..Ask::new("claude", CLAUDE_ARGS)
    };
    Prober::new(pool, "claude", Box::new(ask), parse_claude)
}

/// Codex's limits, asked of its app-server (`account/rateLimits/read`) in `env`.
pub fn codex_probe(pool: impl Into<String>, env: Vec<(String, String)>) -> Prober {
    let ask = Ask {
        env: Some(env),
        calls: Some((CODEX_CALLS, CODEX_ANSWER)),
        ..Ask::new("codex", &["app-server"])
    };
    Prober::new(pool, "codex", Box::new(ask), parse_codex)
}

/// agy's limits (`agy usage --json`). An agy without the command refuses the arguments,
/// and the pool stays unknown.
pub fn agy_probe(pool: impl Into<String>) -> Prober {
    let ask = Ask::new("agy", &["usage", "--json"]);
    Prober::new(pool, "agy", Box::new(ask), parse_agy)
}

/// One CLI run that prints the account's usage.
struct Ask {
    program: OsString,
    args: Vec<OsString>,
    /// The whole environment; `None` is the daemon's.
    env: Option<Vec<(String, String)>>,
    /// JSON-RPC messages for its input, and the id of the answer to wait for.
    calls: Option<(&'static str, u64)>,
}

impl Ask {
    fn new(program: &str, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(OsString::from).collect(),
            env: None,
            calls: None,
        }
    }

    fn name(&self) -> String {
        Path::new(&self.program)
            .file_name()
            .unwrap_or(&self.program)
            .to_string_lossy()
            .into_owned()
    }

    async fn run(&self) -> Result<Vec<u8>, String> {
        let program = openchef_runtime::resolve_program(Path::new(&self.program))
            .map_err(|e| e.to_string())?;
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(&self.args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(env) = &self.env {
            cmd.env_clear().envs(env.iter().cloned());
        }
        // Claude Code prints resets in the local zone: ask for UTC.
        cmd.env("TZ", "UTC").current_dir(std::env::temp_dir());
        let Some((calls, answer)) = self.calls else {
            let out = cmd.stdin(Stdio::null()).output().await;
            let out = out.map_err(|e| e.to_string())?;
            return if out.status.success() {
                Ok(out.stdout)
            } else {
                Err(out.status.to_string())
            };
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("its input or output is missing".to_owned());
        };
        stdin
            .write_all(calls.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut lines = BufReader::new(stdout).lines();
        while let Some(line) = lines.next_line().await.map_err(|e| e.to_string())? {
            let id = serde_json::from_str::<RpcId>(&line).ok().and_then(|m| m.id);
            if id == Some(answer) {
                // `stdin` is open until here: the server ends when it closes.
                return Ok(line.into_bytes());
            }
        }
        Err("it ended without an answer".to_owned())
    }
}

#[derive(Deserialize)]
struct RpcId {
    id: Option<u64>,
}

impl Fetcher for Ask {
    fn fetch(&self, cancel: CancellationToken) -> BoxFuture<'_, Result<Vec<u8>, Error>> {
        Box::pin(async move {
            let cli = self.name();
            let out = tokio::select! {
                () = cancel.cancelled() => return Err(Error::Cancelled { cli }),
                out = tokio::time::timeout(TIMEOUT, self.run()) => out,
            };
            match out {
                Ok(Ok(body)) => Ok(body),
                Ok(Err(reason)) => Err(Error::Request { cli, reason }),
                Err(_) => Err(Error::Request {
                    cli,
                    reason: format!("no answer in {TIMEOUT:?}"),
                }),
            }
        })
    }
}

fn observed(at: OffsetDateTime, windows: Vec<Window>, exhausted: bool) -> Observation {
    Observation {
        pool: String::new(),
        source: Source::Probe,
        at,
        windows,
        exhausted,
    }
}

fn shape(probe: &str, reason: impl Into<String>) -> Error {
    Error::ShapeChanged {
        probe: probe.to_owned(),
        reason: reason.into(),
    }
}

/// The CLI answered, but not with limits (signed out, its service down): this run fails,
/// the next one may work.
fn no_limits(cli: &str, said: &str) -> Error {
    let said = said.lines().next().unwrap_or_default();
    Error::Request {
        cli: cli.to_owned(),
        reason: format!(
            "it showed no limits: {}",
            said.chars().take(120).collect::<String>()
        ),
    }
}

#[derive(Deserialize)]
struct AgyAnswer {
    command: Option<AgyCommand>,
}

#[derive(Deserialize)]
struct AgyCommand {
    data: AgyData,
}

#[derive(Deserialize)]
struct AgyData {
    groups: Vec<AgyGroup>,
}

#[derive(Deserialize)]
struct AgyGroup {
    buckets: Vec<AgyBucket>,
}

#[derive(Deserialize)]
struct AgyBucket {
    id: String,
    window: String,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    #[serde(default)]
    disabled: bool,
}

/// Reads the Gemini models' weekly and 5-hour buckets of `agy usage --json` (1.6.0);
/// a disabled bucket does not apply.
// shortcut: the pool shows Gemini's limits only; agy's Claude and GPT models have their
// own, to be a pool of their own when agents use them.
pub fn parse_agy(body: &[u8], at: OffsetDateTime) -> Result<Observation, Error> {
    let raw: AgyAnswer =
        serde_json::from_slice(body).map_err(|e| shape("agy", format!("decode: {e}")))?;
    let groups = raw
        .command
        .ok_or_else(|| shape("agy", "command missing"))?
        .data
        .groups;
    let mut windows = Vec::new();
    for b in groups.iter().flat_map(|g| &g.buckets) {
        let (name, duration) = match (b.id.starts_with("gemini-"), b.window.as_str()) {
            (true, "5h") => ("five_hour", FIVE_HOURS),
            (true, "weekly") => ("weekly", SEVEN_DAYS),
            _ => continue,
        };
        if b.disabled {
            continue;
        }
        let left = b
            .remaining_fraction
            .ok_or_else(|| shape("agy", format!("{}.remaining_fraction missing", b.id)))?;
        let resets_at = match b.reset_time.as_deref() {
            None | Some("") => None,
            Some(s) => Some(
                OffsetDateTime::parse(s, &Rfc3339)
                    .map_err(|e| shape("agy", format!("{}.reset_time: {e}", b.id)))?,
            ),
        };
        windows.push(Window {
            name: name.to_owned(),
            utilization: clamp(1.0 - left),
            resets_at,
            duration: Some(duration),
        });
    }
    if windows.is_empty() {
        return Err(shape("agy", "no Gemini limit present"));
    }
    Ok(Observation {
        pool: String::new(),
        source: Source::Probe,
        at,
        windows,
        exhausted: false,
    })
}

#[derive(Deserialize)]
struct ClaudeAnswer {
    result: String,
}

/// Reads the plan's two windows from Claude Code's `/usage` text (2.1.352):
/// `Current session: 43% used · … · resets Dec 23 at 12:50am (UTC)`, and the same for
/// `Current week (all models)`. A reset that cannot be read is left out.
pub fn parse_claude(body: &[u8], at: OffsetDateTime) -> Result<Observation, Error> {
    let raw: ClaudeAnswer =
        serde_json::from_slice(body).map_err(|e| shape("claude", format!("decode: {e}")))?;
    let mut windows = Vec::new();
    for (label, name, duration) in [
        ("Current session:", "five_hour", FIVE_HOURS),
        ("Current week (all models):", "weekly", SEVEN_DAYS),
    ] {
        let Some(line) = raw
            .result
            .lines()
            .find_map(|l| l.trim().strip_prefix(label))
        else {
            continue;
        };
        let used = line
            .split_once("% used")
            .and_then(|(n, _)| n.trim().parse::<f64>().ok())
            .ok_or_else(|| shape("claude", format!("{label} has no percentage")))?;
        windows.push(Window {
            name: name.to_owned(),
            utilization: clamp(used / 100.0),
            resets_at: line
                .split_once("resets ")
                .and_then(|(_, when)| claude_reset(when, at)),
            duration: Some(duration),
        });
    }
    if windows.is_empty() {
        return Err(no_limits("claude", &raw.result));
    }
    Ok(observed(at, windows, false))
}

/// `Dec 23 at 12:50am (UTC)` or `Dec 28, 9pm (UTC)` (2.1.356) as such a time nearest to
/// `at`: a reset lies days ahead at most, or has passed; `None` in another form or zone.
fn claude_reset(when: &str, at: OffsetDateTime) -> Option<OffsetDateTime> {
    let when = when.trim().strip_suffix("(UTC)")?.trim();
    let (day, clock) = when.split_once(" at ").or_else(|| when.split_once(", "))?;
    let clock = if clock.contains(':') {
        clock.to_owned()
    } else {
        let (hour, half) = clock.split_at_checked(clock.len().checked_sub(2)?)?;
        format!("{hour}:00{half}")
    };
    let clock = Time::parse(
        &clock,
        format_description!("[hour repr:12 padding:none]:[minute][period case:lower]"),
    )
    .ok()?;
    let form = format_description!("[month repr:short] [day padding:none] [year]");
    // The text names no year: around new year the reset lies in the next one, or in the
    // last one when it has just passed (#704).
    [at.year() - 1, at.year(), at.year() + 1]
        .into_iter()
        .filter_map(|year| {
            let day = Date::parse(&format!("{day} {year}"), form).ok()?;
            Some(day.with_time(clock).assume_utc())
        })
        .min_by_key(|reset| (*reset - at).abs())
}

#[derive(Deserialize)]
struct CodexAnswer {
    result: Option<CodexUsage>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexUsage {
    rate_limits: Option<CodexLimits>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexLimits {
    primary: Option<CodexWindow>,
    secondary: Option<CodexWindow>,
    rate_limit_reached_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexWindow {
    used_percent: Option<f64>,
    window_duration_mins: Option<u64>,
    resets_at: Option<i64>,
}

/// Reads the app-server's `account/rateLimits/read` answer: `primary` and, on paid plans,
/// `secondary`, each with `usedPercent`, `windowDurationMins` and `resetsAt` (epoch
/// seconds).
pub fn parse_codex(body: &[u8], at: OffsetDateTime) -> Result<Observation, Error> {
    let raw: CodexAnswer =
        serde_json::from_slice(body).map_err(|e| shape("codex", format!("decode: {e}")))?;
    if let Some(e) = raw.error {
        return Err(no_limits("codex", &e.to_string()));
    }
    let limits = raw
        .result
        .and_then(|r| r.rate_limits)
        .ok_or_else(|| shape("codex", "rateLimits missing"))?;
    let mut windows = Vec::new();
    for (name, w) in [("primary", limits.primary), ("secondary", limits.secondary)] {
        if let Some(w) = w {
            windows.push(codex_window(name, &w)?);
        }
    }
    if windows.is_empty() {
        return Err(shape("codex", "no window present"));
    }
    Ok(observed(
        at,
        windows,
        limits.rate_limit_reached_type.is_some(),
    ))
}

fn codex_window(name: &str, w: &CodexWindow) -> Result<Window, Error> {
    let used = w
        .used_percent
        .ok_or_else(|| shape("codex", format!("{name}.usedPercent missing")))?;
    let resets_at = w
        .resets_at
        .map(OffsetDateTime::from_unix_timestamp)
        .transpose()
        .map_err(|e| shape("codex", format!("{name}.resetsAt: {e}")))?;
    let duration = w
        .window_duration_mins
        .filter(|&m| m > 0)
        .map(Duration::from_mins);
    // Name by length where known: the 5 h window is "five_hour" however it is listed.
    let name = duration
        .and_then(crate::state::name_by_length)
        .map_or_else(|| canonical(name), str::to_owned);
    Ok(Window {
        name,
        utilization: clamp(used / 100.0),
        resets_at,
        duration,
    })
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use std::os::unix::fs::PermissionsExt as _;

    use tokio_util::sync::CancellationToken;

    use super::{Ask, CODEX_ANSWER, CODEX_CALLS};
    use crate::Error;
    use crate::probe::Fetcher as _;

    fn script(dir: &std::path::Path, body: &str) -> String {
        let path = dir.join("cli");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn a_cli_is_asked_in_the_given_environment() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(dir.path(), r#"echo "$1 $TZ ${HOME-none} $PLAN""#);
        let ask = Ask {
            env: Some(vec![("PLAN".into(), "pro".into())]),
            ..Ask::new(&cli, &["/usage"])
        };
        let out = ask.fetch(CancellationToken::new()).await.unwrap();
        assert_eq!(out, b"/usage UTC none pro\n");
        let cli = script(dir.path(), "exit 3");
        let failed = Ask::new(&cli, &[]).fetch(CancellationToken::new()).await;
        assert!(
            matches!(&failed, Err(Error::Request { cli, reason }) if cli == "cli" && reason.contains('3')),
            "{failed:?}"
        );
    }

    /// The app-server ends when its input closes: it stays open until the answer.
    #[tokio::test]
    async fn an_app_server_is_waited_for_its_answer() {
        let dir = tempfile::tempdir().unwrap();
        let cli = script(
            dir.path(),
            r#"read a; read b; read c
echo '{"id":1,"result":{}}'; echo '{"method":"note"}'; echo not json
case "$c" in *rateLimits/read*) echo '{"id":2,"result":{"ok":true}}';; esac
read closed; exit 0"#,
        );
        let ask = |script: &str| Ask {
            calls: Some((CODEX_CALLS, CODEX_ANSWER)),
            ..Ask::new(script, &["app-server"])
        };
        let out = ask(&cli).fetch(CancellationToken::new()).await.unwrap();
        assert_eq!(out, br#"{"id":2,"result":{"ok":true}}"#);
        let silent = script(dir.path(), "read a; exit 0");
        assert!(ask(&silent).fetch(CancellationToken::new()).await.is_err());
        let cancel = CancellationToken::new();
        cancel.cancel();
        let stopped = ask(&cli).fetch(cancel).await;
        assert!(
            matches!(stopped, Err(Error::Cancelled { .. })),
            "{stopped:?}"
        );
    }
}
