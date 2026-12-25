//! Process generations: starting the agent, its notification, permission and stderr
//! wiring, the handshake that creates, loads and configures the session, and a
//! generation's end.

use std::io::{BufRead as _, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use openchef_procs::{Process, Spec, Stderr};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{Actor, CALL_TIMEOUT, Generation, Internal, STDERR_TAIL, lock};
use crate::Error;
use crate::acp::protocol::{
    ASKING_MODE, ConfigOption, SessionResult, find_option, mcp_servers, offers_asking_mode,
    thought_level,
};
use crate::acp::{Cli, start_error};
use crate::cursor::cli;
use crate::linerpc::{self, CODE_METHOD_NOT_FOUND, Handler, Notifications, Peer, RpcError};
use crate::rawlog::{Dir, RawLog};

/// Why a registry agent without an asking mode does not start outside the sandbox.
pub(crate) const NOT_ASKING: &str = "this agent has no mode that asks before edits and commands, so OpenChef runs it only confined (D-102)";

/// Forwards one generation's notifications in order; updates replayed by
/// `session/load` are dropped here, before any turn can see them.
pub(super) fn forward(
    generation: u64,
    mut notifications: Notifications,
    loading: Arc<AtomicBool>,
    tx: mpsc::UnboundedSender<Internal>,
) {
    drop(tokio::spawn(async move {
        while let Some(n) = notifications.recv().await {
            if n.method == "session/update" && !loading.load(Ordering::SeqCst) {
                drop(tx.send(Internal::Update {
                    generation,
                    params: n.params,
                }));
            }
        }
        drop(tx.send(Internal::Routed { generation }));
    }));
}

pub(super) fn permission_handler(generation: u64, tx: mpsc::UnboundedSender<Internal>) -> Handler {
    Arc::new(move |method, params, cancel| {
        let tx = tx.clone();
        Box::pin(async move {
            if method != "session/request_permission" {
                return Err(RpcError {
                    code: CODE_METHOD_NOT_FOUND,
                    message: format!("OpenChef does not provide {method}"),
                    data: None,
                });
            }
            let (reply, result) = oneshot::channel();
            tx.send(Internal::Permission {
                generation,
                params,
                cancel,
                reply,
            })
            .map_err(|_| RpcError::server("OpenChef session is closed"))?;
            result
                .await
                .unwrap_or_else(|_| Err(RpcError::server("OpenChef session is closed")))
        })
    })
}

pub(super) fn copy_stderr(
    name: &'static str,
    pipe: Option<std::process::ChildStderr>,
    log: &RawLog,
    tail: Arc<Mutex<String>>,
) -> CancellationToken {
    let done = CancellationToken::new();
    let Some(pipe) = pipe else {
        done.cancel();
        return done;
    };
    let writer = log.clone();
    let finished = done.clone();
    let spawned = thread::Builder::new()
        .name("openchef-acp-stderr".to_owned())
        .spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                writer.note(Dir::Stderr, &line);
                let mut t = lock(&tail);
                t.push_str(&line);
                t.push('\n');
                if t.len() > STDERR_TAIL {
                    let cut = (t.len() - STDERR_TAIL..t.len())
                        .find(|i| t.is_char_boundary(*i))
                        .unwrap_or(t.len());
                    t.drain(..cut);
                }
            }
            finished.cancel();
        });
    if let Err(e) = spawned {
        log.note(Dir::Note, &format!("{name}: cannot read stderr: {e}"));
        done.cancel();
    }
    done
}

pub(super) async fn call<R: serde::de::DeserializeOwned>(
    name: &'static str,
    peer: &Peer,
    method: &str,
    params: Value,
) -> Result<R, Error> {
    let none = CancellationToken::new();
    match tokio::time::timeout(CALL_TIMEOUT, peer.call(method, params, &none)).await {
        Ok(Ok(r)) => Ok(r),
        Ok(Err(e)) => Err(start_error(name, e.to_string())),
        Err(_) => Err(start_error(
            name,
            format!("{method}: no response within {CALL_TIMEOUT:?}"),
        )),
    }
}

impl Actor {
    /// Launches a process, then creates the session (or loads it) and configures it.
    pub(super) async fn start(&mut self) -> Result<(), Error> {
        let name = self.cli.name();
        let args = self.cli.args(self.spec.confine.is_some());
        let launch = match *self.cli {
            // A registry agent may be JavaScript that Node runs (#510), and Cursor CLI
            // always is (#482); the other runtimes start only native executables.
            Cli::Generic(_) | Cli::CursorDated(_) => {
                crate::program::start_launch(name, self.cli.binary())?
            }
            Cli::Agy(_) | Cli::OpenCode(_) | Cli::Cursor(_) => crate::program::Launch {
                program: crate::program::start_program(name, self.cli.binary())?,
                script: None,
            },
        };
        let spec = Spec {
            program: launch.program,
            args: launch
                .script
                .into_iter()
                .map(Into::into)
                .chain(args.into_iter().map(Into::into))
                .collect(),
            dir: Some(self.spec.dir.clone()),
            env: self
                .spec
                .env
                .iter()
                .cloned()
                .chain(self.cli.env())
                .chain(self.mcp_config.as_ref().map(|f| {
                    (
                        self.cli.mcp_config_var().to_owned(),
                        f.path().to_string_lossy().into_owned(),
                    )
                }))
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
            stderr: Stderr::Piped,
        };
        let spec = self.spec.confined(spec).map_err(|e| start_error(name, e))?;
        let mut process = tokio::task::spawn_blocking(move || Process::start(spec))
            .await
            .map_err(|e| start_error(name, format!("start task: {e}")))??;
        if let Err(e) = self.spec.spawned(process.identity()).await {
            drop(process.close().await);
            return Err(e);
        }
        let tail = Arc::new(Mutex::new(String::new()));
        let stderr_done = copy_stderr(name, process.take_stderr(), &self.log, Arc::clone(&tail));
        let Some(stdout) = process.take_stdout() else {
            drop(process.close().await);
            return Err(start_error(name, format!("{name} has no stdout")));
        };
        let generation = self.next_generation;
        self.next_generation += 1;
        let log = self.log.clone();
        let options = linerpc::Options {
            log: Some(self.log.clone()),
            handler: Some(permission_handler(generation, self.internal_tx.clone())),
            max_line: None,
            on_protocol_error: Some(Arc::new(move |_line: &[u8], err: &str| {
                log.note(Dir::Note, &format!("{name}: protocol error: {err}"));
            })),
        };
        let (peer, notifications) = Peer::new(stdout, Arc::new(process.stdin()), options);
        let loading = Arc::new(AtomicBool::new(false));
        forward(
            generation,
            notifications,
            Arc::clone(&loading),
            self.internal_tx.clone(),
        );
        drop(self.generations.insert(
            generation,
            Generation {
                peer: peer.clone(),
                process: Some(Arc::new(process)),
                stderr: Arc::clone(&tail),
                stderr_done,
                loading,
                killed: false,
                routed: false,
            },
        ));
        self.current = Some(generation);
        self.respawn = false;
        self.drop_ended();
        if let Err(e) = self.handshake(generation, &peer).await {
            self.kill(generation);
            let tail = lock(&tail).trim().to_owned();
            return Err(if tail.is_empty() {
                e
            } else {
                start_error(name, format!("{e} (stderr: {tail})"))
            });
        }
        Ok(())
    }

    pub(super) async fn handshake(&mut self, generation: u64, peer: &Peer) -> Result<(), Error> {
        let name = self.cli.name();
        // OpenChef offers no client file system or terminal: the CLI uses its own tools,
        // which run in its sandbox and ask OpenChef before leaving it.
        let init = json!({
            "protocolVersion": 1,
            "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
            "clientInfo": { "name": "openchef", "title": "OpenChef", "version": self.cli.client_version() },
        });
        call::<Value>(name, peer, "initialize", init)
            .await
            .map_err(|e| start_error(name, format!("initialize: {e}")))?;
        // A CLI that reads OpenChef's server from its config file is not given it again.
        let servers = if self.mcp_config.is_some() {
            mcp_servers(None)
        } else {
            mcp_servers(self.spec.ask_user.as_ref())
        };
        let cwd = self.spec.dir.to_string_lossy().into_owned();
        let opts = if self.session.id.is_empty() {
            let res: SessionResult = call(
                name,
                peer,
                "session/new",
                json!({ "cwd": cwd, "mcpServers": servers }),
            )
            .await
            .map_err(|e| start_error(name, format!("session/new: {e}")))?;
            if res.session_id.is_empty() {
                return Err(Error::Protocol {
                    runtime: name,
                    reason: "session/new returned no session id".into(),
                    line: String::new(),
                });
            }
            self.session.id = res.session_id;
            res.config_options
        } else {
            self.load(generation, peer, &cwd, servers).await?
        };
        self.configure(peer, opts).await
    }

    /// Resumes the session; the history the CLI replays meanwhile is dropped (D-016).
    pub(super) async fn load(
        &self,
        generation: u64,
        peer: &Peer,
        cwd: &str,
        servers: Value,
    ) -> Result<Vec<ConfigOption>, Error> {
        let name = self.cli.name();
        let Some(loading) = self
            .generations
            .get(&generation)
            .map(|g| Arc::clone(&g.loading))
        else {
            return Err(Error::SessionClosed);
        };
        loading.store(true, Ordering::SeqCst);
        let params = json!({ "sessionId": self.session.id, "cwd": cwd, "mcpServers": servers });
        let result: Result<SessionResult, Error> = call(name, peer, "session/load", params).await;
        let barrier =
            tokio::time::timeout(CALL_TIMEOUT, peer.barrier(&CancellationToken::new())).await;
        loading.store(false, Ordering::SeqCst);
        let res = result.map_err(|e| start_error(name, format!("session/load: {e}")))?;
        match barrier {
            Ok(Ok(())) => Ok(res.config_options),
            Ok(Err(e)) => Err(start_error(name, format!("session/load: {e}"))),
            Err(_) => Err(start_error(name, "session/load: updates did not drain")),
        }
    }

    /// Sets model, thinking level and ACP mode `default` (D-015). The levels on offer
    /// depend on the model, so they are read after the model is set.
    pub(super) async fn configure(
        &mut self,
        peer: &Peer,
        mut opts: Vec<ConfigOption>,
    ) -> Result<(), Error> {
        let name = self.cli.name();
        let id = self.session.id.clone();
        let set = |key: &'static str, value: String| {
            let peer = peer.clone();
            let params = json!({ "sessionId": id, "configId": key, "value": value });
            async move {
                let res: SessionResult = call(name, &peer, "session/set_config_option", params)
                    .await
                    .map_err(|e| start_error(name, format!("set {key}: {e}")))?;
                Ok::<_, Error>(res.config_options)
            }
        };
        if let Some(model) = self.spec.model.clone() {
            let model = if self.cli.is_cursor_cli() {
                cli::model_value(&model, &opts).map_err(|e| start_error(name, e))?
            } else {
                model
            };
            let got = set("model", model).await?;
            if !got.is_empty() {
                opts = got;
            }
        }
        let effort = self.cli.effort_option();
        if let Some(level) = thought_level(effort, self.spec.effort, &opts) {
            let got = set(effort, level).await?;
            if !got.is_empty() {
                opts = got;
            }
        }
        if let Some(mode) = self.mode(&opts)? {
            let got = set("mode", mode.to_owned()).await?;
            if !got.is_empty() {
                opts = got;
            }
        }
        self.model = find_option(&opts, "model")
            .map(|m| {
                if self.cli.is_cursor_cli() {
                    cli::bare_model(&m.current_value).to_owned()
                } else {
                    m.current_value.clone()
                }
            })
            .filter(|m| !m.is_empty());
        Ok(())
    }

    /// The mode to set: the CLI's working mode; for a registry agent its asking mode
    /// (#538, D-102). A registry agent without one decides its own edits and commands,
    /// so it runs only inside OpenChef's sandbox, in the mode it chose itself.
    pub(in crate::acp) fn mode(
        &self,
        opts: &[ConfigOption],
    ) -> Result<Option<&'static str>, Error> {
        let name = self.cli.name();
        if !matches!(*self.cli, Cli::Generic(_)) {
            return Ok(self.cli.work_mode());
        }
        if offers_asking_mode(opts) {
            return Ok(Some(ASKING_MODE));
        }
        if self.spec.confine.is_none() {
            return Err(start_error(name, NOT_ASKING));
        }
        let own = find_option(opts, "mode").map_or("none", |m| m.current_value.as_str());
        self.log.note(
            Dir::Note,
            &format!("{name}: no {ASKING_MODE:?} mode, keeps its own ({own}); confined"),
        );
        Ok(None)
    }

    /// Forgets the generations that ended and whose process was reaped, so a long
    /// session keeps only what can still answer. The current one stays: the next turn
    /// replaces it.
    pub(crate) fn drop_ended(&mut self) {
        let keep = [self.current, self.turn.as_ref().map(|t| t.generation)];
        self.generations.retain(|id, g| {
            keep.contains(&Some(*id))
                || !g.routed
                || g.process.as_ref().is_some_and(|p| p.exit().is_none())
        });
    }

    /// Stops a generation at once; the next turn starts a new one.
    pub(crate) fn kill(&mut self, generation: u64) {
        let name = self.cli.name();
        if self.current == Some(generation) {
            self.respawn = true;
        }
        let Some(g) = self.generations.get_mut(&generation) else {
            return;
        };
        g.killed = true;
        if let Some(p) = g.process.clone() {
            let log = self.log.clone();
            drop(tokio::spawn(async move {
                if let Err(e) = p.terminate(Duration::ZERO, &CancellationToken::new()).await {
                    log.note(Dir::Note, &format!("{name}: kill: {e}"));
                }
            }));
        }
    }
}
