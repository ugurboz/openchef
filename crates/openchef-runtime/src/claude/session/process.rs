//! Process generations: starting the CLI, its reader threads, writing to it and
//! control requests, and a generation's end.

use std::io::{BufRead as _, BufReader, Read};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use openchef_core::PermissionMode;
use openchef_procs::{Process, Spec, Stderr};
use serde_json::Value;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{Actor, EXIT_WAIT, Generation, Internal, MAX_LINE, STDERR_TAIL, start_error};
use crate::claude::args::{Launch, build_args, project_skills, rules_file};
use crate::claude::protocol::{ControlResponse, control_request};
use crate::rawlog::{Dir, RawLog};
use crate::{Error, EventBody, Failure, FailureKind, SessionSpec};

impl Actor {
    /// Whether this session runs its commands with Claude's `PowerShell` tool (D-129). A
    /// read-only session (plan) runs none.
    pub(super) fn powershell(&self) -> bool {
        self.options.confined_powershell
            && self.spec.confine.is_some()
            && self.spec.mode != PermissionMode::Plan
    }

    /// Starts a process. With `fallback`, a failed start is retried once with the other
    /// identity flag: whether Claude has a transcript is only certain after a result
    /// (D-013).
    pub(super) async fn spawn(
        &mut self,
        schema: Option<Value>,
        fallback: bool,
    ) -> Result<(), Error> {
        let resume = self.started;
        match self.spawn_once(resume, schema.clone()).await {
            Ok(()) => Ok(()),
            Err(e) if !fallback || self.closed || matches!(e, Error::SpawnRejected { .. }) => {
                Err(e)
            }
            Err(first) => {
                self.log.note(Dir::Note, &format!("claude: start with resume={resume} failed, retrying with resume={}: {first}", !resume));
                self.spawn_once(!resume, schema)
                    .await
                    .map_err(|second| start_error(format!("{first}; then {second}")))
            }
        }
    }

    pub(super) async fn spawn_once(
        &mut self,
        resume: bool,
        schema: Option<Value>,
    ) -> Result<(), Error> {
        let mcp = self
            .mcp_config
            .as_ref()
            .map(|f| f.path().to_string_lossy().into_owned());
        let args = build_args(
            &self.spec,
            &Launch {
                session_id: &self.session.id,
                resume,
                schema: schema.as_ref(),
                mcp_config: mcp.as_deref(),
                powershell: self.powershell(),
                rules: rules_file(&self.spec.dir),
                skills: &project_skills(&self.spec.dir),
            },
        );
        let spec = Spec {
            program: crate::program::start_program(crate::claude::NAME, &self.options.binary)?,
            args: self
                .options
                .prefix_args
                .iter()
                .chain(args.iter())
                .map(Into::into)
                .collect(),
            dir: Some(self.spec.dir.clone()),
            env: process_env(&self.spec, self.powershell())
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            stderr: Stderr::Piped,
        };
        let spec = self.spec.confined(spec).map_err(start_error)?;
        let mut process = tokio::task::spawn_blocking(move || Process::start(spec))
            .await
            .map_err(|e| start_error(format!("start task: {e}")))??;
        if let Err(e) = self.spec.spawned(process.identity()).await {
            drop(process.close().await);
            return Err(e);
        }
        let generation = self.next_generation;
        self.next_generation += 1;
        let stdin = process.stdin();
        let stdout = process.take_stdout();
        let stderr_pipe = process.take_stderr();
        let tail = Arc::new(Mutex::new(String::new()));
        self.start_readers(generation, stdout, stderr_pipe, Arc::clone(&tail));
        self.generations.insert(
            generation,
            Generation {
                process: Some(Arc::new(process)),
                stdin: Some(stdin),
                stderr: tail,
                ..Generation::detached()
            },
        );
        self.current = Some(generation);
        self.schema = schema;
        self.respawn = false;
        self.drop_ended();
        if let Err(e) = self
            .control(generation, "initialize", self.options.init_timeout)
            .await
        {
            self.kill(generation);
            let tail = self.stderr_tail(generation);
            return Err(start_error(if tail.is_empty() {
                format!("initialize: {e}")
            } else {
                format!("initialize: {e} (stderr: {tail})")
            }));
        }
        Ok(())
    }

    pub(super) fn start_readers(
        &self,
        generation: u64,
        stdout: Option<std::process::ChildStdout>,
        stderr: Option<std::process::ChildStderr>,
        tail: Arc<Mutex<String>>,
    ) {
        let (stderr_done_tx, stderr_done_rx) = std::sync::mpsc::channel::<()>();
        if let Some(pipe) = stderr {
            let log = self.log.clone();
            drop(
                thread::Builder::new()
                    .name("openchef-claude-stderr".to_owned())
                    .spawn(move || {
                        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                            log.note(Dir::Stderr, &line);
                            let mut t = tail.lock().unwrap_or_else(PoisonError::into_inner);
                            t.push_str(&line);
                            t.push('\n');
                            if t.len() > STDERR_TAIL {
                                let cut = t.len() - STDERR_TAIL;
                                let cut = (cut..t.len())
                                    .find(|i| t.is_char_boundary(*i))
                                    .unwrap_or(t.len());
                                t.drain(..cut);
                            }
                        }
                        drop(stderr_done_tx);
                    }),
            );
        } else {
            drop(stderr_done_tx);
        }
        let log = self.log.clone();
        let tx = self.internal_tx.clone();
        drop(
            thread::Builder::new()
                .name("openchef-claude-reader".to_owned())
                .spawn(move || {
                    if let Some(stdout) = stdout {
                        read_lines(stdout, &log, |line| {
                            tx.send(Internal::Line { generation, line }).is_ok()
                        });
                    }
                    // stdout can close before stderr is fully read; wait briefly for it so a
                    // crash report carries the CLI's last words.
                    let _stderr_done = stderr_done_rx.recv_timeout(EXIT_WAIT);
                    drop(tx.send(Internal::Gone { generation }));
                }),
        );
    }

    pub(super) fn stderr_tail(&self, generation: u64) -> String {
        self.generations
            .get(&generation)
            .map_or_else(String::new, |g| {
                g.stderr
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .trim()
                    .to_owned()
            })
    }

    /// Stops a generation immediately; the next turn starts a new one.
    pub(super) fn kill(&mut self, generation: u64) {
        if self.current == Some(generation) {
            self.respawn = true;
        }
        let Some(g) = self.generations.get_mut(&generation) else {
            return;
        };
        g.killed = true;
        if let Some(p) = &g.process {
            let p = Arc::clone(p);
            drop(tokio::spawn(async move {
                p.terminate(Duration::ZERO, &CancellationToken::new()).await
            }));
        }
    }

    pub(super) fn gone(&mut self, generation: u64) {
        let Some(g) = self.generations.get_mut(&generation) else {
            return;
        };
        g.done = true;
        let killed = g.killed;
        for token in g.perms.values() {
            token.cancel();
        }
        // Its stdin thread waits for this close; nothing is written to it any more.
        if let Some(stdin) = g.stdin.take() {
            stdin.close();
        }
        if self.current == Some(generation) && !self.closed {
            self.respawn = true; // an unexpected exit is recovered on the next turn
        }
        if self
            .turn
            .as_ref()
            .is_some_and(|t| t.generation == generation)
        {
            let (kind, message) = if killed {
                (
                    self.stop_kind(),
                    "claude process stopped by OpenChef".to_owned(),
                )
            } else {
                let tail = self.stderr_tail(generation);
                let base = "claude exited during the turn";
                (
                    FailureKind::Crashed,
                    if tail.is_empty() {
                        base.to_owned()
                    } else {
                        format!("{base}: {tail}")
                    },
                )
            };
            self.end_turn(EventBody::TurnFailed(Failure::new(kind, message)));
        }
        self.drop_ended();
    }

    /// Forgets the generations that ended and whose process was reaped, so a long
    /// session keeps only what can still answer (#704). The current one stays: the next
    /// turn replaces it.
    pub(super) fn drop_ended(&mut self) {
        let keep = [self.current, self.turn.as_ref().map(|t| t.generation)];
        self.generations.retain(|id, g| {
            keep.contains(&Some(*id))
                || !g.done
                || g.process.as_ref().is_some_and(|p| p.exit().is_none())
        });
    }

    // --- writing and control requests ----------------------------------------------

    pub(super) fn write(&self, generation: u64, value: &Value) {
        let raw = value.to_string().into_bytes();
        self.log.line(Dir::Send, &raw);
        if let Some(stdin) = self
            .generations
            .get(&generation)
            .and_then(|g| g.stdin.as_ref())
        {
            let mut line = raw;
            line.push(b'\n');
            // A failed write means the process is going away, which `gone` reports.
            drop(stdin.queue(line));
        }
    }

    /// Sends a control request and waits for its response.
    pub(super) async fn control(
        &mut self,
        generation: u64,
        subtype: &str,
        timeout: Duration,
    ) -> Result<ControlResponse, String> {
        self.control_seq += 1;
        let id = format!("{subtype}-{}", self.control_seq);
        drop(self.controls.insert(id.clone(), None));
        self.write(generation, &control_request(&id, subtype));
        let deadline = Instant::now() + timeout;
        let answered = self
            .wait_until(deadline, |a| {
                a.controls.get(&id).is_some_and(Option::is_some)
                    || a.generations.get(&generation).is_none_or(|g| g.done)
            })
            .await;
        let response = self.controls.remove(&id).flatten();
        match response {
            Some(r) if r.subtype == "error" => Err(format!("{subtype} rejected: {}", r.error)),
            Some(r) => Ok(r),
            None if answered => Err(format!("{subtype}: the session is closed")),
            None => Err(format!("{subtype}: timed out after {timeout:?}")),
        }
    }
}

/// Reads JSON lines, logging every raw line before parsing (raw first). `deliver`
/// returns false when nobody listens any more.
pub(super) fn read_lines(stdout: impl Read, log: &RawLog, mut deliver: impl FnMut(Value) -> bool) {
    let mut reader = BufReader::with_capacity(64 << 10, stdout);
    loop {
        match crate::linerpc::read_line(&mut reader, MAX_LINE) {
            Ok(Some(line)) if line.is_empty() => {}
            Ok(Some(line)) => {
                log.line(Dir::Recv, &line);
                match serde_json::from_slice::<Value>(&line) {
                    Ok(v) => {
                        if !deliver(v) {
                            return;
                        }
                    }
                    Err(e) => log.note(Dir::Note, &format!("claude: protocol error: {e}")),
                }
            }
            Ok(None) => return,
            Err(e) => {
                log.note(Dir::Note, &format!("claude: read: {e}"));
                return;
            }
        }
    }
}

/// How long the first turn with the user's connectors waits for them to connect.
const CONNECT_MS: &str = "15000";

/// Characters for the list of the user's skills, which every new session reads (D-158).
/// With their first words the right one is still found; with names alone it was not.
const SKILL_LIST: &str = "14000";

/// How long Anthropic keeps what a session read, unless the user chose (D-163).
const CACHE_TTL: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";

/// The CLI's environment: the spec's, plus the MCP tool timeout Claude reads from
/// `MCP_TOOL_TIMEOUT` (milliseconds) when OpenChef's server needs a longer one, and the
/// switches for the `PowerShell` tool. Without the first, Claude turns that tool off as soon
/// as a rule denies any `Bash` command, and OpenChef's invariants do (D-129).
pub(super) fn process_env(spec: &SessionSpec, powershell: bool) -> Vec<(String, String)> {
    let timeout = spec.ask_user.as_ref().and_then(|m| m.tool_timeout);
    let ours = [
        timeout.map(|t| ("MCP_TOOL_TIMEOUT", t.as_millis().to_string())),
        powershell.then(|| ("CLAUDE_CODE_USE_POWERSHELL_TOOL", "1".to_owned())),
        // Claude's shell launcher ends with 5 (access denied) in an `AppContainer`, whatever
        // the command returned (#680).
        powershell.then(|| ("CLAUDE_CODE_DISABLE_WINDOWS_SHELL_LAUNCHER", "1".to_owned())),
        // Else a subagent or a command could work on after the turn (D-135).
        spec.own_setup
            .is_some()
            .then(|| ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1".to_owned())),
        // Else a `cd` into a task's worktree holds for Chef's later commands too (#702).
        spec.own_setup
            .is_some()
            .then(|| ("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR", "1".to_owned())),
        // Without the user's connectors nothing is worth waiting for: `alwaysLoad` brings
        // our server before the turn. With them Chef's turn needs one right away (D-160).
        spec.own_setup
            .as_ref()
            .map(|o| if o.connectors { CONNECT_MS } else { "0" })
            .map(|ms| ("CLAUDE_CODE_MCP_STARTUP_WAIT_MS", ms.to_owned())),
        spec.own_setup
            .is_some()
            .then(|| ("SLASH_COMMAND_TOOL_CHAR_BUDGET", SKILL_LIST.to_owned())),
        // A worker's steps follow each other within minutes, so it takes the cheaper cache,
        // as Claude's own subagents do; Chef waits for people and keeps the hour (D-163).
        (spec.own_setup.is_none() && !spec.env.iter().any(|(k, _)| k == CACHE_TTL))
            .then(|| (CACHE_TTL, "5m".to_owned())),
    ];
    let mut env = spec.env.clone();
    for (key, value) in ours.into_iter().flatten() {
        env.retain(|(k, _)| k != key);
        env.push((key.to_owned(), value));
    }
    env
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::super::super::ClaudeOptions;
    use super::super::super::args::tests::spec;
    use super::super::Actor;
    use super::process_env;
    use crate::SessionRef;
    use crate::rawlog::RawLog;

    /// #704: a generation that ended and whose process is gone is dropped, with its
    /// stdin; the current one stays for the next turn to replace.
    #[test]
    fn ended_generations_are_dropped() {
        let session = SessionRef {
            runtime: "claude".into(),
            id: "s".into(),
        };
        let options = Arc::new(ClaudeOptions::default());
        let mut a = Actor::new(options, spec(), RawLog::discard(), session, false);
        let old = a.attach_detached();
        let current = a.attach_detached();
        a.gone(old);
        a.gone(current);
        let left: Vec<u64> = a.generations.keys().copied().collect();
        assert_eq!(left, [current]);
    }

    /// D-135: in the user's own setup nothing works on after the turn. #702: and every
    /// command starts in the session's folder. And the first turn does not wait for the
    /// user's connectors.
    #[test]
    fn the_users_own_setup_has_its_switches() {
        let mut s = spec();
        s.own_setup = Some(crate::OwnSetup::default());
        let on = |k: &str| (k.to_owned(), "1".to_owned());
        assert_eq!(
            process_env(&s, false),
            [
                on("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS"),
                on("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR"),
                ("CLAUDE_CODE_MCP_STARTUP_WAIT_MS".to_owned(), "0".to_owned()),
                (
                    "SLASH_COMMAND_TOOL_CHAR_BUDGET".to_owned(),
                    "14000".to_owned()
                ),
            ]
        );
    }

    /// D-163: a worker takes the cheaper cache, and the user's own choice holds.
    #[test]
    fn a_workers_cache_lasts_five_minutes_unless_the_user_chose() {
        let mut s = spec();
        let ttl = |s: &crate::SessionSpec| {
            let env = process_env(s, false);
            let of = env.into_iter().filter(|(k, _)| k == super::CACHE_TTL);
            of.map(|(_, v)| v).collect::<Vec<_>>()
        };
        assert_eq!(ttl(&s), ["5m"]);
        s.env = vec![(super::CACHE_TTL.into(), "1h".into())];
        assert_eq!(ttl(&s), ["1h"]);
        s.env.clear();
        s.own_setup = Some(crate::OwnSetup::default());
        assert!(ttl(&s).is_empty(), "Chef keeps the hour");
    }

    /// D-129: only a session with the `PowerShell` tool gets its switches, and they win
    /// over the user's own values.
    #[test]
    fn powershell_switches() {
        let mut s = spec();
        s.env = vec![("CLAUDE_CODE_USE_POWERSHELL_TOOL".into(), "0".into())];
        let cache = ("CLAUDE_CODE_PROMPT_CACHE_TTL".to_owned(), "5m".to_owned());
        assert_eq!(process_env(&s, false), [s.env[0].clone(), cache.clone()]);
        let on = |k: &str| (k.to_owned(), "1".to_owned());
        assert_eq!(
            process_env(&s, true),
            [
                on("CLAUDE_CODE_USE_POWERSHELL_TOOL"),
                on("CLAUDE_CODE_DISABLE_WINDOWS_SHELL_LAUNCHER"),
                cache,
            ]
        );
    }
}
