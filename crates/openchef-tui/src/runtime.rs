//! The TUI's I/O (D-043): the terminal, a thread reading keys, an actor owning the
//! daemon connection, and the loop that feeds their messages to [`App::update`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossterm::event::Event as TermEvent;
use openchef_api::{
    ApprovalListParams, ChefSetParams, Client, ListParams, MergeResult, NOTIFY_EVENT,
    NOTIFY_WATCH_ENDED, QuotaParams, RejectParams, WatchEnded, WatchParams, friendly,
};
use openchef_engine::Event;
use openchef_runtime::BoxFuture;
use ratatui::Terminal;
use ratatui::backend::Backend;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::app::{App, Cmd, LIST_LIMIT, Msg};
use crate::keys::{Normaliser, Paster, Platform};

/// What a dial does when the daemon is not running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dial {
    /// Starts it, as the CLI does: when the TUI opens, and when the user asks (`/start`,
    /// #606).
    Start,
    /// Only dials: a daemon the user stopped stays stopped.
    Again,
}

/// Dials the daemon, starting it on [`Dial::Start`]; the error is for the user.
pub type Connect = Arc<dyn Fn(Dial) -> BoxFuture<'static, Result<Client, String>> + Send + Sync>;

/// Lets the user edit text in their editor (`$VISUAL`, `$EDITOR`) and returns the
/// result; the terminal belongs to the editor meanwhile.
pub type Editor = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

/// What a [`session`]'s observer wants after each batch of messages.
#[derive(Debug, Clone, PartialEq)]
pub enum Control {
    /// Keep going.
    Continue,
    /// Apply this message next (tests drive the TUI like a user).
    Inject(Msg),
    /// End the session.
    Stop,
}

/// Messages waiting for the loop at most.
const QUEUE: usize = 1024;
/// Daemon calls waiting for the actor at most; more wait in the session, never dropped
/// (#206). Refreshes queue apart, see [`Outbox`].
const CMD_QUEUE: usize = 64;
/// How long leaving waits for the input thread, which looks at `stop` every 100 ms.
const INPUT_STOP: Duration = Duration::from_secs(1);
/// The slowest redial.
const MAX_BACKOFF: Duration = Duration::from_secs(5);

/// Runs `app` on `terminal` until it quits: draws, waits for a message (a key, the
/// daemon, the one-second tick) and applies it. `messages` carries keys from the input
/// thread; `sender` is the same channel's sender for the actor. `observe` sees the state
/// after every batch (the TUI passes `|_| Control::Continue`). Returns the final state.
///
/// # Errors
///
/// [`Error::Terminal`] when drawing fails.
pub async fn session<B: Backend>(
    terminal: &mut Terminal<B>,
    mut app: App,
    sender: mpsc::Sender<Msg>,
    mut messages: mpsc::Receiver<Msg>,
    connect: Connect,
    editor: Editor,
    mut observe: impl FnMut(&App) -> Control,
) -> Result<App, Error>
where
    B::Error: std::fmt::Display,
{
    let stop = CancellationToken::new();
    let (calls, call_rx) = mpsc::channel(CMD_QUEUE);
    // One refresh waits at most: a slow daemon skips ticks instead of piling them up.
    let (refreshes, refresh_rx) = mpsc::channel(1);
    // The user's start of a stopped daemon; one waits at most.
    let (starts, start_rx) = mpsc::channel(1);
    let mut outbox = Outbox::new(calls, refreshes);
    let sender_for_observer = sender.clone();
    let actor = tokio::spawn(connection(
        connect,
        Inbox {
            calls: call_rx,
            refreshes: refresh_rx,
            starts: start_rx,
        },
        sender,
        stop.clone(),
    ));
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let result = async {
        // Waits for room apart from `outbox`, which the loop changes meanwhile.
        let room_for = outbox.calls.clone();
        loop {
            crate::view::draw(terminal, &mut app).map_err(|e| Error::Terminal(e.to_string()))?;
            let first = tokio::select! {
                m = messages.recv() => Some(m),
                _ = tick.tick() => Some(Some(Msg::Tick)),
                // Never `send().await`: the actor may itself wait for this loop to take
                // its messages, and both would wait for ever (#206).
                room = room_for.reserve(), if outbox.waiting() => {
                    outbox.room(room);
                    None
                }
            };
            let Some(first) = first else {
                continue;
            };
            let Some(first) = first else {
                return Ok(());
            };
            // Apply everything already waiting before drawing again.
            let mut batch = VecDeque::from([first]);
            while let Ok(m) = messages.try_recv() {
                batch.push_back(m);
            }
            app.now = Some(time::OffsetDateTime::now_utc());
            while let Some(m) = batch.pop_front() {
                let tick = matches!(m, Msg::Tick);
                let mut calls = Vec::new();
                for c in app.update(m) {
                    let Some(c) = run_here(&app, c, &sender_for_observer) else {
                        continue;
                    };
                    if matches!(c, Cmd::StartDaemon) {
                        // The connection reads no calls while the daemon is gone. A
                        // full channel already holds a start, so this one is not needed.
                        starts.try_send(()).ok();
                        continue;
                    }
                    if let Cmd::EditPlan { id, text } = c {
                        // The editor owns the terminal until it exits; redraw everything.
                        let edit = Arc::clone(&editor);
                        let result = tokio::task::block_in_place(|| edit(&text));
                        terminal
                            .clear()
                            .map_err(|e| Error::Terminal(e.to_string()))?;
                        // Not through the queue: events may have filled it meanwhile,
                        // and the edit would be lost.
                        batch.push_front(Msg::Edited { id, result });
                        continue;
                    }
                    calls.push(c);
                }
                outbox.send(tick, calls);
            }
            if app.quit {
                return Ok(());
            }
            match observe(&app) {
                Control::Continue => {}
                Control::Stop => return Ok(()),
                // Queued behind what is waiting, as a key would be.
                Control::Inject(m) => drop(sender_for_observer.try_send(m)),
            }
        }
    }
    .await;
    stop.cancel();
    drop(outbox);
    // The actor ends at once on `stop`; a panic in it changes nothing for the user now.
    drop(actor.await);
    result.map(|()| app)
}

/// Where the session sends daemon calls (#206). Sending never waits: the actor may be
/// waiting for the session to take its messages. A user's action that finds the
/// actor's queue full waits in `queued`, in order, and is never dropped; a tick's
/// refresh goes as one batch, skipped while another one still waits, so a daemon
/// slower than the tick cannot fill the queue.
struct Outbox {
    calls: mpsc::Sender<Cmd>,
    refreshes: mpsc::Sender<Vec<Cmd>>,
    /// User calls the actor's queue had no room for yet; the session sends them as
    /// room appears. Grows only with what the user does, not with the ticks.
    queued: VecDeque<Cmd>,
}

impl Outbox {
    fn new(calls: mpsc::Sender<Cmd>, refreshes: mpsc::Sender<Vec<Cmd>>) -> Self {
        Self {
            calls,
            refreshes,
            queued: VecDeque::new(),
        }
    }

    /// Sends the calls one message produced; `tick` when that was the one-second tick.
    fn send(&mut self, tick: bool, cmds: Vec<Cmd>) {
        let mut refresh = Vec::new();
        for c in cmds {
            if tick && repeated(&c) {
                refresh.push(c);
            } else {
                self.queued.push_back(c);
            }
        }
        self.flush();
        if !refresh.is_empty() {
            // Full: the previous refresh has not started yet; the next tick catches up.
            drop(self.refreshes.try_send(refresh));
        }
    }

    /// Moves queued calls to the actor while its queue has room.
    fn flush(&mut self) {
        while let Some(c) = self.queued.pop_front() {
            match self.calls.try_send(c) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(c)) => {
                    self.queued.push_front(c);
                    return;
                }
                // The actor has ended, which it does only when the session ends.
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.queued.clear();
                    return;
                }
            }
        }
    }

    /// Sends the first queued call with the room the actor's queue made, then as many
    /// more as fit.
    fn room(&mut self, room: Result<mpsc::Permit<'_, Cmd>, mpsc::error::SendError<()>>) {
        match room {
            Ok(permit) => {
                if let Some(c) = self.queued.pop_front() {
                    permit.send(c);
                }
                self.flush();
            }
            // The actor has ended, which it does only when the session ends.
            Err(_) => self.queued.clear(),
        }
    }

    /// Whether calls wait for room in the actor's queue.
    fn waiting(&self) -> bool {
        !self.queued.is_empty()
    }
}

/// The two queues [`connection`] reads, the ends of an [`Outbox`].
struct Inbox {
    calls: mpsc::Receiver<Cmd>,
    refreshes: mpsc::Receiver<Vec<Cmd>>,
    starts: mpsc::Receiver<()>,
}

/// A read that every tick makes again, so a skipped one loses nothing.
const fn repeated(cmd: &Cmd) -> bool {
    match cmd {
        Cmd::RefreshTasks
        | Cmd::RefreshApprovals
        | Cmd::Get(_)
        | Cmd::Quota
        | Cmd::Chef
        | Cmd::Away => true,
        Cmd::Clis
        | Cmd::ClisHere(_)
        | Cmd::Watch(_)
        | Cmd::Past(_)
        | Cmd::Unwatch(_)
        | Cmd::Cancel(_)
        | Cmd::Retry(_)
        | Cmd::Merge(_)
        | Cmd::Report(_)
        | Cmd::Diff(_)
        | Cmd::Decide(_)
        | Cmd::GetPlan(_)
        | Cmd::ApprovePlan(_)
        | Cmd::RejectPlan(_)
        | Cmd::EditPlan { .. }
        | Cmd::SavePlan(_)
        | Cmd::GetSettings
        | Cmd::GetListed
        | Cmd::SetSettings { .. }
        | Cmd::ChatSend { .. }
        | Cmd::ChatWatch(_)
        | Cmd::ChatUnwatch(_)
        | Cmd::ChatList { .. }
        | Cmd::Projects(_)
        | Cmd::GetConfig
        | Cmd::SetConfig(_)
        | Cmd::GetMemory
        | Cmd::ForgetLesson(_)
        | Cmd::SetMemory(_)
        | Cmd::SwitchCli(_)
        | Cmd::SandboxCheck
        | Cmd::SetSandbox(_)
        | Cmd::SetAway(_)
        | Cmd::SetChef(_)
        | Cmd::StopChef
        | Cmd::StatusLine(_)
        | Cmd::Remember(_)
        | Cmd::Copy(_)
        | Cmd::OpenPage(_)
        | Cmd::FolderKind(_)
        | Cmd::StartDaemon
        | Cmd::WatchApprovals(_) => false,
    }
}

/// What the actor does next.
enum Step {
    Stop,
    Call(Cmd),
    Note(Option<openchef_runtime::linerpc::Notification>),
    Refresh,
    Batch(Vec<Cmd>),
}

/// Finds out what kind of folder `dir` is in a task of its own and sends the answer
/// back as a message.
/// Runs in the session what never goes to the daemon, off the daemon connection so a
/// slow one holds up no call; `None` when done here. The rest goes back to be sent.
fn run_here(app: &App, c: Cmd, back: &mpsc::Sender<Msg>) -> Option<Cmd> {
    match c {
        Cmd::StatusLine(input) => {
            if let Some(command) = app.statusline.clone() {
                let back = back.clone();
                drop(tokio::spawn(async move {
                    let out = run_status_line(&command, input).await;
                    drop(back.send(Msg::StatusLine(out)).await);
                }));
            }
        }
        // Probing every CLI takes a while; on the connection, the calls behind it
        // waited (found live: a message sat in "sending…" for a minute after start).
        Cmd::ClisHere(why) => spawn_clis(why, back.clone()),
        // git runs in its own task: a key press never waits for it (#105).
        Cmd::FolderKind(dir) => spawn_folder_kind(dir, back.clone()),
        Cmd::Copy(text) if crate::clipboard::on_this_mac() => {
            crate::clipboard::spawn_pbcopy(text, back.clone());
        }
        Cmd::Copy(text) => copy_out(&text, back),
        Cmd::OpenPage(page) => crate::page::spawn_open(page, back.clone()),
        Cmd::Remember(line) => {
            if let Some(path) = &app.history_file
                && let Err(why) = crate::history::append(path, &line)
            {
                drop(back.try_send(Msg::Failed(why)));
            }
        }
        other @ (Cmd::RefreshTasks
        | Cmd::Clis
        | Cmd::Get(_)
        | Cmd::Watch(_)
        | Cmd::Past(_)
        | Cmd::Unwatch(_)
        | Cmd::Cancel(_)
        | Cmd::Retry(_)
        | Cmd::Merge(_)
        | Cmd::Report(_)
        | Cmd::Diff(_)
        | Cmd::Quota
        | Cmd::Chef
        | Cmd::RefreshApprovals
        | Cmd::WatchApprovals(_)
        | Cmd::Decide(_)
        | Cmd::GetPlan(_)
        | Cmd::ApprovePlan(_)
        | Cmd::RejectPlan(_)
        | Cmd::EditPlan { .. }
        | Cmd::SavePlan(_)
        | Cmd::GetSettings
        | Cmd::GetListed
        | Cmd::SetSettings { .. }
        | Cmd::ChatSend { .. }
        | Cmd::ChatWatch(_)
        | Cmd::ChatUnwatch(_)
        | Cmd::ChatList { .. }
        | Cmd::Projects(_)
        | Cmd::GetConfig
        | Cmd::SetConfig(_)
        | Cmd::GetMemory
        | Cmd::ForgetLesson(_)
        | Cmd::SetMemory(_)
        | Cmd::SwitchCli(_)
        | Cmd::SandboxCheck
        | Cmd::SetSandbox(_)
        | Cmd::Away
        | Cmd::SetAway(_)
        | Cmd::SetChef(_)
        | Cmd::StopChef
        | Cmd::StartDaemon) => return Some(other),
    }
    None
}

fn spawn_clis(why: String, back: mpsc::Sender<Msg>) {
    drop(tokio::spawn(async move {
        let found = tokio::task::spawn_blocking(move || crate::clis::Detected::here(why));
        let msg = match found.await {
            Ok(found) => Msg::Clis(Box::new(found)),
            Err(e) => Msg::Failed(format!("checking the CLIs failed: {e}")),
        };
        // A closed channel means the TUI is leaving; the answer is no longer needed.
        drop(back.send(msg).await);
    }));
}

/// Why the daemon did not check the CLIs, as the screen says it.
fn unchecked(e: &openchef_api::Error) -> String {
    let older = matches!(
        e,
        openchef_api::Error::Rpc(openchef_runtime::linerpc::Error::Rpc { error, .. })
            if error.code == openchef_runtime::linerpc::CODE_METHOD_NOT_FOUND
    );
    if older {
        "The OpenChef service is older than this OpenChef: restart it (openchef daemon stop)"
            .to_owned()
    } else {
        format!("The OpenChef service did not check them ({e})")
    }
}

fn spawn_check(client: &Client, back: mpsc::Sender<Msg>) {
    let checking = client.clis_check_apart();
    drop(tokio::spawn(async move {
        // A daemon that is older or gone does not check: the CLIs are checked here.
        let msg = match checking.await {
            Ok(w) => Msg::Clis(Box::new(w.into())),
            Err(e) => Msg::ClisUnchecked(unchecked(&e)),
        };
        // A closed channel means the TUI is leaving; the answer is no longer needed.
        drop(back.send(msg).await);
    }));
}

fn spawn_folder_kind(dir: String, back: mpsc::Sender<Msg>) {
    drop(tokio::spawn(async move {
        let at = std::path::Path::new(&dir);
        let (kind, branch) = tokio::join!(crate::folders::kind(at), crate::folders::branch(at));
        // A closed channel means the TUI is leaving; the answer is no longer needed.
        drop(back.send(Msg::FolderKind { dir, kind, branch }).await);
    }));
}

/// Owns the daemon connection: dials (with backoff), runs calls one at a time and
/// forwards notifications, all as messages. A user's call, a notification and `stop`
/// go before the next call of a refresh (#206); `stop` also ends a call in flight.
async fn connection(
    connect: Connect,
    mut inbox: Inbox,
    msgs: mpsc::Sender<Msg>,
    stop: CancellationToken,
) {
    let mut backoff = Duration::from_millis(250);
    // Started when the TUI opens; later only when the user asks, so `openchef daemon
    // stop` is not undone by an open TUI (#606).
    let mut dial = Dial::Start;
    let mut down = false;
    // The refresh being run, one call per turn of the loop.
    let mut refresh = VecDeque::new();
    loop {
        let dialled = tokio::select! {
            c = connect(dial) => c,
            () = stop.cancelled() => return,
        };
        dial = Dial::Again;
        down |= dialled.is_err();
        if down {
            let (reads, late) = waiting_calls(&mut inbox.calls);
            refresh.extend(reads);
            if !late.is_empty() && msgs.send(Msg::Unsent(late)).await.is_err() {
                return;
            }
        }
        let mut client = match dialled {
            Ok(c) => c,
            Err(why) => {
                // Asked during a redial: the start's answer is the next one shown.
                if inbox.starts.try_recv().is_ok() {
                    dial = Dial::Start;
                    continue;
                }
                if msgs.send(Msg::Disconnected(why)).await.is_err() {
                    return;
                }
                tokio::select! {
                    () = tokio::time::sleep(backoff) => {}
                    Some(()) = inbox.starts.recv() => dial = Dial::Start,
                    () = stop.cancelled() => return,
                }
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };
        down = false;
        backoff = Duration::from_millis(250);
        // Quitting must not wait for a slow daemon's answer (#206).
        client.cancel_calls_with(stop.clone());
        for m in hello(&client) {
            if msgs.send(m).await.is_err() {
                client.close();
                return;
            }
        }
        loop {
            let msg = match next_step(&mut client, &mut inbox, &refresh, &stop).await {
                Step::Stop => {
                    client.close();
                    return;
                }
                // The daemon's check of every CLI takes a while: the calls behind it
                // go on meanwhile (#581).
                Step::Call(Cmd::Clis) => {
                    spawn_check(&client, msgs.clone());
                    None
                }
                Step::Call(c) => Some(call(&client, c).await),
                Step::Refresh => match refresh.pop_front() {
                    Some(c) => Some(call(&client, c).await),
                    None => None,
                },
                Step::Note(n) => n.map_or_else(
                    || {
                        Some(Msg::Disconnected(
                            "the OpenChef service closed the connection".into(),
                        ))
                    },
                    |n| notification(&n.method, n.params),
                ),
                Step::Batch(b) => {
                    refresh.extend(b);
                    None
                }
            };
            let Some(msg) = msg else {
                continue;
            };
            let lost = matches!(msg, Msg::Disconnected(_));
            if lost {
                // Asked before this connection stood: it must not start a daemon that
                // the user stopped since (#606). Nothing waiting is fine.
                inbox.starts.try_recv().ok();
                down = true;
                refresh.clear();
            }
            if msgs.send(msg).await.is_err() {
                client.close();
                return;
            }
            if lost {
                break;
            }
        }
    }
}

/// What the TUI hears first of a new connection.
fn hello(client: &Client) -> Vec<Msg> {
    let mut hello = vec![Msg::Connected];
    if client.daemon.older_than(env!("CARGO_PKG_VERSION")) {
        hello.push(Msg::Failed(format!(
            "OpenChef was updated, but its {} service still runs. When it is done, close and open openchef: the update then applies.",
            client.daemon.daemon_version
        )));
    }
    hello
}

/// What the actor does next: a user's call and a notification go before the next call of
/// a refresh (#206).
async fn next_step(
    client: &mut Client,
    inbox: &mut Inbox,
    refresh: &VecDeque<Cmd>,
    stop: &CancellationToken,
) -> Step {
    tokio::select! {
        biased;
        () = stop.cancelled() => Step::Stop,
        c = inbox.calls.recv() => c.map_or(Step::Stop, Step::Call),
        n = client.notification() => Step::Note(n),
        () = std::future::ready(()), if !refresh.is_empty() => Step::Refresh,
        b = inbox.refreshes.recv(), if refresh.is_empty() => {
            b.map_or(Step::Stop, Step::Batch)
        }
    }
}

/// Takes the calls that waited while there was no connection: the reads, which go on with
/// the next one, and what would act, which must not run late (#704). A connection asks for
/// the lists of conversations itself, and counts their answers.
fn waiting_calls(calls: &mut mpsc::Receiver<Cmd>) -> (Vec<Cmd>, Vec<Cmd>) {
    let (mut reads, mut late) = (Vec::new(), Vec::new());
    while let Ok(c) = calls.try_recv() {
        if c.acts() {
            late.push(c);
        } else if !matches!(c, Cmd::ChatList { .. }) {
            reads.push(c);
        }
    }
    (reads, late)
}

/// A daemon notification as a message; `None` for methods of later API versions.
fn notification(method: &str, params: serde_json::Value) -> Option<Msg> {
    match method {
        NOTIFY_EVENT => serde_json::from_value::<Event>(params)
            .ok()
            .map(|e| Msg::Event(Box::new(e))),
        openchef_api::NOTIFY_CHAT_MESSAGE => {
            serde_json::from_value::<openchef_api::MessageWire>(params)
                .ok()
                .map(|m| Msg::ChatMessage(Box::new(m)))
        }
        NOTIFY_WATCH_ENDED => {
            serde_json::from_value::<WatchEnded>(params)
                .ok()
                .map(|w| Msg::WatchEnded {
                    id: w.id,
                    reason: w.reason,
                })
        }
        _ => None,
    }
}

/// The answer to a `config/set`: a saved file is applied at once.
async fn config_set(
    client: &Client,
    saved: Result<openchef_api::ConfigWire, openchef_api::Error>,
) -> Msg {
    match saved {
        Ok(config) => Msg::ConfigSaved {
            config: Box::new(config),
            reload: client.reload_config().await.map_err(|e| e.to_string()),
        },
        Err(e) => Msg::Failed(friendly(&e)),
    }
}

/// Writes `[sandbox] default` through `config/set`, the rest of the file as it is;
/// answers the mode the file holds after it.
async fn set_sandbox(client: &Client, on: bool) -> Result<bool, openchef_api::Error> {
    let mut c = client.config().await?;
    c.sandbox = on;
    Ok(client.set_config(&c).await?.sandbox)
}

/// What Chef's memory holds now, also after a change to it.
async fn memory_now(client: &Client) -> Msg {
    match client.memory_list().await {
        Ok(m) => Msg::Memory(Box::new(m)),
        Err(e) => Msg::Failed(friendly(&e)),
    }
}

/// Runs one daemon call; its answer or failure as a message.
#[allow(clippy::too_many_lines, reason = "one short arm per daemon call")]
async fn call(client: &Client, cmd: Cmd) -> Msg {
    let failed = |e: &openchef_api::Error| Msg::Failed(friendly(e));
    match cmd {
        Cmd::RefreshTasks => match client
            .list(&ListParams {
                active: false,
                limit: Some(LIST_LIMIT),
            })
            .await
        {
            Ok(tasks) => Msg::Tasks(tasks),
            Err(e) => failed(&e),
        },
        Cmd::Get(id) => match client.get(&id).await {
            Ok(d) => Msg::Detail(Box::new(d)),
            Err(e) => failed(&e),
        },
        Cmd::Watch(id) => match client
            .watch(&WatchParams {
                id: id.clone(),
                replay: true,
            })
            .await
        {
            Ok(w) => Msg::Watched {
                id,
                events: w.events,
                omitted: w.omitted,
            },
            Err(e) => failed(&e),
        },
        Cmd::Past(id) => {
            let replay = WatchParams {
                id: id.clone(),
                replay: true,
            };
            match client.watch(&replay).await {
                Ok(w) => {
                    // The watch of an ended task may be over already.
                    drop(client.unwatch(&id).await);
                    Msg::Past(w.events)
                }
                Err(e) => failed(&e),
            }
        }
        Cmd::Unwatch(id) => match client.unwatch(&id).await {
            Ok(()) => Msg::Tick,
            Err(e) => failed(&e),
        },
        Cmd::Cancel(id) => match client.cancel(&id).await {
            Ok(t) => Msg::Acted(format!("task {} cancelled", t.id)),
            Err(e) => failed(&e),
        },
        Cmd::Retry(id) => match client.retry(&id).await {
            Ok(t) => Msg::Acted(format!("task {} restarted", t.id)),
            Err(e) => failed(&e),
        },
        Cmd::Merge(id) => match client.merge(&id).await {
            Ok(m) => Msg::Acted(merged(&m)),
            Err(e) => failed(&e),
        },
        Cmd::Report(id) => match client.report(&id).await {
            Ok(r) => Msg::Report(Box::new(r)),
            Err(e) => failed(&e),
        },
        Cmd::Diff(id) => match client.diff(&id).await {
            Ok(d) => Msg::Diff(d),
            Err(e) => failed(&e),
        },
        Cmd::GetSettings => match client.settings().await {
            Ok(s) => Msg::Settings(Box::new(s)),
            Err(e) => failed(&e),
        },
        Cmd::GetListed => match client.settings().await {
            Ok(s) => Msg::Listed(s.listed),
            Err(e) => failed(&e),
        },
        Cmd::SetSettings { settings, persist } => match client
            .set_settings(&openchef_api::SetSettingsParams {
                settings: *settings,
                persist,
            })
            .await
        {
            Ok(s) => Msg::Settings(Box::new(s)),
            Err(e) => failed(&e),
        },
        Cmd::ChatSend {
            dir,
            conversation,
            text,
            choices,
        } => match client
            .chat_send_choosing(
                &openchef_api::ChatSendParams {
                    dir,
                    conversation,
                    text: text.clone(),
                },
                &choices,
            )
            .await
        {
            Ok(s) => Msg::ChatSent(Box::new(s)),
            Err(e) => Msg::ChatRefused {
                text,
                why: friendly(&e),
            },
        },
        Cmd::ChatWatch(id) => match client
            .chat_watch(&openchef_api::ChatGetParams { id, limit: None })
            .await
        {
            Ok(c) => Msg::Chat(Box::new(c)),
            Err(e) => failed(&e),
        },
        Cmd::ChatUnwatch(id) => match client.chat_unwatch(id).await {
            Ok(()) => Msg::Tick,
            Err(e) => failed(&e),
        },
        Cmd::ChatList { dir, resume } => match client
            .chat_list(&openchef_api::ChatListParams { dir, limit: None })
            .await
        {
            Ok(l) => Msg::Conversations {
                list: l.conversations,
                resume,
            },
            Err(e) => failed(&e),
        },
        Cmd::Projects(cwd) => match client
            .find_projects(&openchef_api::FindProjectParams {
                text: String::new(),
                cwd,
            })
            .await
        {
            Ok(p) => Msg::Projects(p.projects),
            Err(e) => failed(&e),
        },
        Cmd::GetConfig => match client.config().await {
            Ok(c) => Msg::Config(Box::new(c)),
            Err(e) => Msg::ConfigFailed(friendly(&e)),
        },
        Cmd::GetMemory => memory_now(client).await,
        Cmd::ForgetLesson(id) => match client.memory_forget(id).await {
            Ok(_) => memory_now(client).await,
            Err(e) => failed(&e),
        },
        Cmd::SetMemory(on) => match client.memory_set(on).await {
            Ok(_) => memory_now(client).await,
            Err(e) => failed(&e),
        },
        Cmd::SetConfig(c) => config_set(client, client.set_config(&c).await).await,
        Cmd::SwitchCli(s) => config_set(client, client.switch_cli(&s).await).await,
        Cmd::SandboxCheck => match client.sandbox_check().await {
            Ok(w) => Msg::SandboxCheck(Box::new(w)),
            Err(e) => failed(&e),
        },
        Cmd::Away => match client.away().await {
            Ok(w) => Msg::Away(w),
            Err(e) => failed(&e),
        },
        Cmd::SetAway(w) => match client.set_away(w).await {
            Ok(w) => Msg::AwaySet(w),
            Err(e) => failed(&e),
        },
        Cmd::SetChef(runtime) => match client.set_chef(&ChefSetParams { runtime }).await {
            Ok(c) => Msg::Chef(Box::new(c)),
            Err(e) => failed(&e),
        },
        Cmd::StopChef => match client.interrupt_chef().await {
            Ok(c) => Msg::Chef(Box::new(c)),
            Err(e) => failed(&e),
        },
        Cmd::SetSandbox(on) => match set_sandbox(client, on).await {
            Ok(saved) => Msg::SandboxSet(saved),
            Err(e) => failed(&e),
        },
        Cmd::Clis => match client.clis_check().await {
            Ok(w) => Msg::Clis(Box::new(w.into())),
            Err(e) => Msg::ClisUnchecked(unchecked(&e)),
        },
        Cmd::ClisHere(why) => {
            match tokio::task::spawn_blocking(move || crate::clis::Detected::here(why)).await {
                Ok(found) => Msg::Clis(Box::new(found)),
                Err(e) => Msg::Failed(format!("checking the CLIs failed: {e}")),
            }
        }
        Cmd::Quota => match client.quota(&QuotaParams::default()).await {
            Ok(q) => Msg::Quota(Box::new(q)),
            Err(e) => failed(&e),
        },
        Cmd::Chef => match client.chef().await {
            Ok(c) => Msg::Chef(Box::new(c)),
            Err(e) => failed(&e),
        },
        Cmd::RefreshApprovals => match client.approvals(&ApprovalListParams::default()).await {
            Ok(list) => Msg::Approvals(list),
            Err(e) => failed(&e),
        },
        Cmd::WatchApprovals(dir) => {
            match client
                .approval_watch(&openchef_api::ApprovalWatchParams { dir })
                .await
            {
                Ok(()) => Msg::Tick,
                Err(e) => failed(&e),
            }
        }
        Cmd::Decide(p) => match client.decide(&p).await {
            Ok(a) => Msg::Decided(Box::new(a)),
            Err(e) => failed(&e),
        },
        Cmd::GetPlan(id) => match client.plan(&id).await {
            Ok(p) => Msg::Plan(Box::new(p)),
            Err(e) => failed(&e),
        },
        Cmd::ApprovePlan(id) => match client.approve_plan(&id).await {
            Ok(t) => Msg::Acted(format!("plan of {} approved; its steps run", t.id)),
            Err(e) => failed(&e),
        },
        Cmd::RejectPlan(id) => match client
            .reject_plan(&RejectParams {
                id,
                reason: Some("rejected in the TUI".into()),
            })
            .await
        {
            Ok(t) => Msg::Acted(format!("plan of {} rejected; the task is cancelled", t.id)),
            Err(e) => failed(&e),
        },
        Cmd::SavePlan(p) => match client.edit_plan(&p).await {
            Ok(r) => Msg::Plan(Box::new(r)),
            Err(e) => failed(&e),
        },
        // The session runs the editor itself; this never reaches the actor.
        // The session runs the status line command itself; this never reaches the actor.
        Cmd::StatusLine(_) => Msg::StatusLine(Err("not run on the daemon connection".to_owned())),
        // The session writes the history file, asks git for a folder's kind and hands a
        // start to the dial itself; these never reach the actor.
        Cmd::Remember(_)
        | Cmd::Copy(_)
        | Cmd::OpenPage(_)
        | Cmd::FolderKind(_)
        | Cmd::StartDaemon => Msg::Tick,
        Cmd::EditPlan { id, .. } => Msg::Edited {
            id,
            result: Err("the editor runs in the TUI, not the daemon connection".into()),
        },
    }
}

/// Writes `text` to the terminal's clipboard (OSC 52) between two draws, where the
/// sequence moves no cursor; a failure reaches the user through `back`.
fn copy_out(text: &str, back: &mpsc::Sender<Msg>) {
    use std::io::Write as _;
    let mut out = std::io::stdout();
    let msg = match out
        .write_all(crate::clipboard::osc52(text).as_bytes())
        .and_then(|()| out.flush())
    {
        // No terminal says whether it took the sequence, so this does not claim it (#624).
        Ok(()) => Msg::Copied(
            "sent Chef's message to the terminal's clipboard; if it is not there, select it with shift and the mouse"
                .to_owned(),
        ),
        Err(e) => Msg::Failed(format!("could not copy: {e}")),
    };
    // A full queue only loses the note.
    drop(back.try_send(msg));
}

/// What `merge` did, for the status bar.
fn merged(m: &MergeResult) -> String {
    let branch = m.task.branch.as_deref().unwrap_or("the task's branch");
    let into = m.into.as_deref().unwrap_or("HEAD");
    let commit = m.commit.as_deref().map_or("", |c| c.get(..12).unwrap_or(c));
    let said = match m.outcome.as_str() {
        "fast_forward" => format!("fast-forwarded {into} to {branch} ({commit})"),
        "merge" => format!("merged {branch} into {into} ({commit})"),
        "in_place" => format!("task {} worked in its folder; nothing to merge", m.task.id),
        "nothing" => format!("task {} changed no file; nothing to merge", m.task.id),
        _ => format!(
            "merging {branch} into {into} conflicts in {}; nothing was changed",
            m.conflicts.join(", ")
        ),
    };
    if m.hooks_skipped.is_empty() {
        said
    } else {
        // The status bar is one line: the report says the rest (#575).
        format!("{said}; hooks did not run: {}", m.hooks_skipped.join(", "))
    }
}

/// Reads keys and resizes on its own thread (crossterm's reads block) until stopped.
pub struct Input {
    stop: Arc<AtomicBool>,
    /// Set while an editor owns the terminal, so its keys are not read here.
    paused: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Input {
    /// Starts reading into `sender`.
    ///
    /// # Errors
    ///
    /// When the thread cannot start.
    pub fn start(sender: mpsc::Sender<Msg>) -> Result<Self, Error> {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let hold = Arc::clone(&paused);
        let thread = std::thread::Builder::new()
            .name("openchef-tui-input".into())
            .spawn(move || {
                let mut keys = Normaliser::new(Platform::current());
                let mut paster = Paster::default();
                while !flag.load(Ordering::Relaxed) {
                    if hold.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    // Polling with a timeout lets the thread notice `stop`.
                    match crossterm::event::poll(Duration::from_millis(100)) {
                        Ok(false) => continue,
                        Ok(true) => {}
                        Err(_) => return,
                    }
                    let Some(msgs) = read_burst(&mut keys, &mut paster) else {
                        return;
                    };
                    for msg in msgs {
                        if sender.blocking_send(msg).is_err() {
                            return;
                        }
                    }
                }
            })
            .map_err(|e| Error::Terminal(format!("start the input thread: {e}")))?;
        Ok(Self {
            stop,
            paused,
            thread: Some(thread),
        })
    }

    /// The flag that pauses reading while an editor runs.
    #[must_use]
    pub fn pause_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }
}

/// Reads every event already waiting (one burst): keys through the normaliser, a
/// paste (bracketed on unix, a burst of keys on Windows, R6.6) as one message, and a
/// resize with the window's rows. `None` when the terminal cannot be read.
#[allow(
    clippy::wildcard_enum_match_arm,
    reason = "crossterm's Event and mouse kinds: focus events, drags and moves are not used"
)]
fn read_burst(keys: &mut Normaliser, paster: &mut Paster) -> Option<Vec<Msg>> {
    let mut out = Vec::new();
    let mut burst = Vec::new();
    loop {
        match crossterm::event::read().ok()? {
            TermEvent::Key(k) => burst.extend(keys.key(k)),
            TermEvent::Paste(text) => {
                out.extend(keys_to_msgs(paster, std::mem::take(&mut burst)));
                out.push(Msg::Paste(text));
            }
            TermEvent::Mouse(m) => {
                use crossterm::event::{MouseButton, MouseEventKind};
                let msg = match m.kind {
                    MouseEventKind::Down(MouseButton::Left) => Some(Msg::Click(m.column, m.row)),
                    MouseEventKind::ScrollUp => Some(Msg::Scroll(true)),
                    MouseEventKind::ScrollDown => Some(Msg::Scroll(false)),
                    _ => None,
                };
                if let Some(msg) = msg {
                    out.extend(keys_to_msgs(paster, std::mem::take(&mut burst)));
                    out.push(msg);
                }
            }
            // Windows reports the console buffer's size; the window is what is drawn.
            TermEvent::Resize(_, rows) => {
                out.extend(keys_to_msgs(paster, std::mem::take(&mut burst)));
                let window = crossterm::terminal::size().map_or(rows, |(_, r)| r);
                out.push(Msg::Resize(window));
            }
            _ => {}
        }
        let windows = Platform::current() == Platform::Windows;
        let next_key = if windows {
            crate::keys::KEY_GAP
        } else {
            Duration::ZERO
        };
        if crossterm::event::poll(next_key).ok()? {
            continue;
        }
        // A console writes a paste line by line: wait briefly for the next piece.
        let piece = windows && crate::keys::may_continue(&burst);
        if !piece || !crossterm::event::poll(crate::keys::PASTE_GAP).ok()? {
            break;
        }
    }
    out.extend(keys_to_msgs(paster, burst));
    Some(out)
}

/// A burst's keys as messages: on Windows, which cannot mark a paste, a burst that is
/// a paste becomes one; on unix a paste arrives bracketed and keys stay keys.
fn keys_to_msgs(paster: &mut Paster, keys: Vec<crossterm::event::KeyEvent>) -> Vec<Msg> {
    match Platform::current() {
        Platform::Windows => crate::keys::paste_shortcuts(
            paster.burst(keys, Instant::now()),
            openchef_procs::console::clipboard_text,
        ),
        Platform::Unix => keys.into_iter().map(Msg::Key).collect(),
    }
}

/// `ctrl+break` and closing the console window end the session like `/quit`, so the
/// terminal guard restores the console the user's shell shares (R6.6); without a
/// handler Windows ends the process before `Drop` runs. Unix has no such signals here:
/// raw mode delivers `ctrl+c` as a key.
#[cfg(windows)]
fn console_signals(sender: mpsc::Sender<Msg>) {
    use tokio::signal::windows::{ctrl_break, ctrl_close};
    let (Ok(mut brk), Ok(mut close)) = (ctrl_break(), ctrl_close()) else {
        // Without the handlers the console works as before; only these two exits
        // skip the restore.
        return;
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = brk.recv() => {}
            _ = close.recv() => {}
        }
        // The session may be gone already; then there is nothing left to end.
        drop(sender.send(Msg::Leave).await);
    });
}

#[cfg(not(windows))]
#[allow(
    clippy::needless_pass_by_value,
    reason = "the same signature as the Windows one, which keeps the sender"
)]
fn console_signals(_: mpsc::Sender<Msg>) {}

/// Said once when the console has no virtual terminal processing.
const LEGACY_CONSOLE: &str =
    "this console has no colours (legacy mode); Windows Terminal shows them";

/// Why the TUI does not start in Git Bash's mintty without a pseudo console.
const NOT_A_CONSOLE: &str = "the TUI needs a Windows console: run openchef in Windows \
                                 Terminal, or \"winpty openchef\" in Git Bash";

/// Checks the console before raw mode (R6.6): standard input must be a console the TUI
/// can read keys from (mintty without a pseudo console hands it a pipe, and every key
/// would be lost). Returns whether the console lacks virtual terminal processing (the
/// legacy console): crossterm then draws every colour black, so the TUI draws without
/// colours and with the console glyphs.
///
/// # Errors
///
/// [`Error::Terminal`] with [`NOT_A_CONSOLE`].
fn console_check() -> Result<bool, Error> {
    if !openchef_procs::console::stdin_is_console() {
        return Err(Error::Terminal(NOT_A_CONSOLE.to_owned()));
    }
    #[cfg(windows)]
    {
        Ok(!crossterm::ansi_support::supports_ansi())
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

/// How long the custom status line command may take.
const STATUS_LINE_TIMEOUT: Duration = Duration::from_secs(1);

/// Runs the custom status line command through the shell with `input` on stdin, as
/// Claude Code's `statusLine`; its stdout lines, or why it failed.
async fn run_status_line(command: &str, input: String) -> Result<Vec<String>, String> {
    use tokio::io::AsyncWriteExt as _;
    let mut cmd = if cfg!(windows) {
        // `/D`: not the user's AutoRun, which could print or change directory first.
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/D").arg("/C").arg(command);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let run = async {
        let mut child = cmd.spawn().map_err(|e| format!("cannot start: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            // A command that ignores its input closes the pipe early; that is fine.
            drop(stdin.write_all(input.as_bytes()).await);
        }
        let out = child
            .wait_with_output()
            .await
            .map_err(|e| format!("failed: {e}"))?;
        if !out.status.success() {
            return Err(format!("exited with {}", out.status));
        }
        // `cmd` writes in the console's OEM code page (857 on Turkish Windows).
        Ok(openchef_procs::console::decode_output(&out.stdout)
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(2)
            .map(str::to_owned)
            .collect())
    };
    tokio::time::timeout(STATUS_LINE_TIMEOUT, run)
        .await
        .map_err(|_| "took longer than 1 s".to_owned())?
}

/// The real editor: leaves the TUI's screen, runs `$VISUAL` or `$EDITOR` (else `vi`,
/// `notepad` on Windows) on a temporary file and comes back.
fn system_editor(paused: Arc<AtomicBool>) -> Editor {
    Arc::new(move |text: &str| {
        paused.store(true, Ordering::Relaxed);
        // Let the input thread finish its current poll before the editor reads keys.
        std::thread::sleep(Duration::from_millis(120));
        restore();
        let result = crate::editor::run(text);
        let back = crossterm::terminal::enable_raw_mode()
            .and_then(|()| {
                crossterm::execute!(
                    std::io::stdout(),
                    crossterm::terminal::EnterAlternateScreen,
                    crossterm::event::EnableMouseCapture
                )
            })
            .map_err(|e| Error::Terminal(e.to_string()))
            .and_then(|()| bracketed_paste());
        paused.store(false, Ordering::Relaxed);
        back.map_err(|e| format!("terminal: {e}"))?;
        result
    })
}

impl Drop for Input {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Once the terminal is gone, crossterm reads its end of file for ever and never
        // returns to see `stop`; the process is about to exit and ends that thread.
        let deadline = Instant::now() + INPUT_STOP;
        while !thread.is_finished() {
            if Instant::now() >= deadline {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // A panicked input thread has nothing left to clean up.
        drop(thread.join());
    }
}

/// Puts the terminal in raw mode on the alternate screen and restores it on drop and
/// on a panic, so the user's shell is never left broken.
pub struct TerminalGuard;

/// Leaves raw mode and the alternate screen; errors are ignored because there is no
/// better terminal to report them on.
fn restore() {
    #[cfg(unix)]
    drop(crossterm::execute!(
        std::io::stdout(),
        crossterm::event::DisableBracketedPaste
    ));
    drop(crossterm::terminal::disable_raw_mode());
    drop(crossterm::execute!(
        std::io::stdout(),
        crossterm::event::DisableMouseCapture,
        crossterm::terminal::LeaveAlternateScreen,
        crossterm::cursor::Show
    ));
}

impl TerminalGuard {
    /// Enters raw mode and the alternate screen and installs the panic hook.
    ///
    /// # Errors
    ///
    /// When the terminal refuses.
    pub fn enter() -> Result<Self, Error> {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore();
            previous(info);
        }));
        crossterm::terminal::enable_raw_mode()
            .map_err(|e| Error::Terminal(format!("raw mode: {e}")))?;
        let guard = Self;
        crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)
            .map_err(|e| Error::Terminal(format!("alternate screen: {e}")))?;
        // Clicks reach the TUI; selecting text takes shift (option in iTerm2) meanwhile.
        crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)
            .map_err(|e| Error::Terminal(format!("mouse: {e}")))?;
        bracketed_paste()?;
        Ok(guard)
    }
}

/// Unix terminals mark a paste when asked, so it never reads as typed keys; Windows
/// consoles cannot (crossterm refuses there), and the input thread finds pastes as
/// bursts instead.
#[cfg(unix)]
fn bracketed_paste() -> Result<(), Error> {
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste)
        .map_err(|e| Error::Terminal(format!("bracketed paste: {e}")))
}

#[cfg(not(unix))]
#[allow(
    clippy::unnecessary_wraps,
    reason = "the same signature as the unix one, which can fail"
)]
const fn bracketed_paste() -> Result<(), Error> {
    Ok(())
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore();
    }
}

/// What the TUI starts with, from the user's configuration.
#[derive(Debug, Clone, Default)]
pub struct Start {
    /// `[tui]` from `config.toml`.
    pub tui: openchef_config::Tui,
    /// The folder new tasks run in (`--dir`); `None` is the current directory.
    pub dir: Option<std::path::PathBuf>,
    /// The permission mode new tasks get by default (settings `defaultMode`).
    pub permissions: String,
    /// The OpenChef home, for the input history; `None` keeps it in memory.
    pub home: Option<std::path::PathBuf>,
    /// `[sandbox] default`: the TUI's tasks start in the sandbox (D-067).
    pub sandbox: bool,
    /// `openchef --continue`: reopen the folder's last conversation (R7.O4).
    pub continue_last: bool,
    /// The agents in `config.toml`, for `/agent` (#318).
    pub agents: Vec<String>,
    /// The user's UTC offset for event times (#316); the caller reads it while it has
    /// one thread, as Unix requires. `None` is UTC.
    pub local_offset: Option<time::UtcOffset>,
}

/// Opens the TUI on this terminal until the user quits, set up from `start`.
///
/// # Errors
///
/// When the terminal or the runtime cannot be set up, or drawing fails.
pub fn run(connect: Connect, prefill: Option<&str>, start: Start) -> Result<(), Error> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::Terminal(format!("runtime: {e}")))?;
    // Before raw mode: a console the TUI cannot read keys from is refused at once.
    let legacy = console_check()?;
    let left = rt.block_on(async {
        let guard = TerminalGuard::enter()?;
        let backend = ratatui::backend::CrosstermBackend::new(std::io::stdout());
        let mut terminal =
            Terminal::new(backend).map_err(|e| Error::Terminal(format!("terminal: {e}")))?;
        let (sender, messages) = mpsc::channel(QUEUE);
        let input = Input::start(sender.clone())?;
        console_signals(sender.clone());
        let editor = system_editor(input.pause_flag());
        let cwd = start.dir.clone().or_else(|| std::env::current_dir().ok());
        let mut app = App {
            cwd: cwd
                .as_ref()
                .map_or_else(String::new, |d| d.to_string_lossy().into_owned()),
            history_file: start.home.as_ref().map(|h| h.join("history")),
            layout: start.tui.layout,
            statusline: start.tui.statusline,
            default_permissions: start.permissions,
            no_color: legacy || std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()),
            glyphs: if legacy {
                crate::glyphs::Glyphs::Console
            } else {
                crate::glyphs::resolve(start.tui.glyphs, Platform::current(), |k| {
                    std::env::var(k).ok()
                })
            },
            notice: legacy.then(|| LEGACY_CONSOLE.to_owned()),
            sandbox: start.sandbox,
            agent_names: start.agents,
            local_offset: start.local_offset.unwrap_or(time::UtcOffset::UTC),
            chat: crate::chat::Chat {
                continue_last: start.continue_last,
                ..crate::chat::Chat::default()
            },
            ..App::default()
        };
        if let Ok(size) = terminal.size() {
            app.rows = size.height;
        }
        if let Some(path) = &app.history_file {
            match crate::history::load(path) {
                Ok(entries) => app.input.load_history(entries),
                Err(why) => app.notice = Some(why),
            }
        }
        if !app.cwd.is_empty() {
            // Shown when git answers; the first frame does not wait for it.
            spawn_folder_kind(app.cwd.clone(), sender.clone());
        }
        if let Some(text) = prefill {
            // `openchef "<request>"`: the request waits in the input line for Enter.
            app.input.set(text);
            app.focus = crate::app::Focus::Input;
        }
        let result = session(
            &mut terminal,
            app,
            sender,
            messages,
            connect,
            editor,
            |_| Control::Continue,
        )
        .await;
        drop(input);
        drop(guard);
        result.map(drop)
    });
    // A check of the CLIs may still run (`Detected::here`); dropping the runtime would
    // wait for it, seconds after the user left.
    rt.shutdown_background();
    left
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests")]

    use std::sync::Arc;

    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::{CMD_QUEUE, Connect, Dial, Inbox, Outbox, connection, run_status_line};
    use crate::app::{Cmd, Msg};

    /// #606: the connection starts the daemon on its first dial and when the user asks,
    /// never on a plain redial, so a daemon the user stopped stays stopped.
    #[tokio::test]
    async fn the_connection_starts_the_daemon_only_when_asked() {
        let (dials, mut dialled) = mpsc::unbounded_channel();
        let connect: Connect = Arc::new(move |dial: Dial| {
            dials.send(dial).unwrap();
            Box::pin(async { Err("the daemon is not running".to_owned()) })
        });
        let (_calls, calls) = mpsc::channel(1);
        let (_refreshes, refreshes) = mpsc::channel(1);
        let (starts, start_rx) = mpsc::channel(1);
        let (msgs, mut shown) = mpsc::channel(16);
        let stop = CancellationToken::new();
        let inbox = Inbox {
            calls,
            refreshes,
            starts: start_rx,
        };
        let actor = tokio::spawn(connection(connect, inbox, msgs, stop.clone()));
        assert_eq!(
            dialled.recv().await,
            Some(Dial::Start),
            "when the TUI opens"
        );
        assert!(matches!(shown.recv().await, Some(Msg::Disconnected(_))));
        assert_eq!(dialled.recv().await, Some(Dial::Again), "a redial");
        starts.send(()).await.unwrap();
        let asked = loop {
            match dialled.recv().await {
                Some(Dial::Again) => {}
                other => break other,
            }
        };
        assert_eq!(asked, Some(Dial::Start), "the user asked");
        stop.cancel();
        actor.await.unwrap();
    }

    /// #606: the user asks for a start while a redial finds the daemon already running.
    /// That start is done with: when the user stops the daemon later, it stays stopped.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_start_asked_for_before_a_reconnect_does_not_undo_a_later_stop() {
        use std::io::{BufRead as _, Write as _};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (stop_daemon, stopped) = std::sync::mpsc::channel::<()>();
        // A daemon that answers `initialize`, then closes when the user stops it.
        let daemon = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            let asked: serde_json::Value = serde_json::from_str(&line).unwrap();
            let answer = serde_json::json!({
                "jsonrpc": "2.0",
                "id": asked["id"],
                "result": { "version": openchef_api::VERSION, "daemonVersion": "t", "pid": 1 },
            });
            writeln!(stream, "{answer}").unwrap();
            stopped.recv().unwrap();
            stream.shutdown(std::net::Shutdown::Both).unwrap();
        });
        let (starts, start_rx) = mpsc::channel(1);
        let (dials, mut dialled) = mpsc::unbounded_channel();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connect: Connect = Arc::new(move |dial: Dial| {
            dials.send(dial).unwrap();
            let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let (socket, starts) = (socket.clone(), starts.clone());
            Box::pin(async move {
                if n != 1 {
                    return Err("the daemon is not running".to_owned());
                }
                // The user asks while this redial is under way.
                starts.try_send(()).unwrap();
                openchef_api::Client::dial_without_token(&socket, "test")
                    .await
                    .map_err(|e| e.to_string())
            })
        });
        let (_calls, calls) = mpsc::channel(1);
        let (_refreshes, refreshes) = mpsc::channel(1);
        let (msgs, mut shown) = mpsc::channel(16);
        let stop = CancellationToken::new();
        let inbox = Inbox {
            calls,
            refreshes,
            starts: start_rx,
        };
        let actor = tokio::spawn(connection(connect, inbox, msgs, stop.clone()));
        while !matches!(shown.recv().await, Some(Msg::Connected)) {}
        stop_daemon.send(()).unwrap();
        let mut seen = Vec::new();
        while seen.len() < 4 {
            seen.push(dialled.recv().await.unwrap());
        }
        assert_eq!(
            seen,
            [Dial::Start, Dial::Again, Dial::Again, Dial::Again],
            "a stopped daemon was started unasked"
        );
        stop.cancel();
        actor.await.unwrap();
        daemon.join().unwrap();
    }

    /// #704: what acts and still waited when the connection was gone goes back to the user
    /// instead of running whenever the daemon is back; reads go on.
    #[tokio::test]
    async fn a_waiting_action_does_not_run_on_a_later_connection() {
        let connect: Connect = Arc::new(|_| Box::pin(async { Err("no daemon".to_owned()) }));
        let (calls, call_rx) = mpsc::channel(4);
        let (_refreshes, refreshes) = mpsc::channel(1);
        let (_starts, starts) = mpsc::channel(1);
        let (msgs, mut shown) = mpsc::channel(16);
        let stop = CancellationToken::new();
        calls.send(Cmd::Cancel("a".into())).await.unwrap();
        let inbox = Inbox {
            calls: call_rx,
            refreshes,
            starts,
        };
        let actor = tokio::spawn(connection(connect, inbox, msgs, stop.clone()));
        assert_eq!(
            shown.recv().await,
            Some(Msg::Unsent(vec![Cmd::Cancel("a".into())]))
        );
        stop.cancel();
        actor.await.unwrap();

        let (calls, mut waiting) = mpsc::channel(4);
        let list = Cmd::ChatList {
            dir: String::new(),
            resume: true,
        };
        for c in [Cmd::GetSettings, list, Cmd::StopChef] {
            calls.send(c).await.unwrap();
        }
        assert_eq!(
            super::waiting_calls(&mut waiting),
            (vec![Cmd::GetSettings], vec![Cmd::StopChef])
        );
    }

    /// What the user edited reaches the plan though a busy daemon filled the message queue
    /// while the editor had the terminal.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_edited_plan_survives_a_full_queue() {
        let (sender, messages) = mpsc::channel(4);
        let connect: Connect = Arc::new(|_| Box::pin(std::future::pending()));
        let busy = sender.clone();
        let editor: super::Editor = Arc::new(move |_| {
            while busy.try_send(Msg::Tick).is_ok() {}
            Ok("not a plan".to_owned())
        });
        let plan: openchef_api::PlanResult = serde_json::from_value(serde_json::json!({
            "task": {
                "id": "aaaaaaaaa1", "kind": "pipeline", "status": "awaiting_approval",
                "prompt": "add rate limiting", "mode": "team", "importance": "high",
                "repo": "/r", "permissionMode": "manual",
                "createdAt": "2026-11-30T08:00:00Z", "updatedAt": "2026-11-30T08:00:00Z",
            },
            "plan": { "title": "Rate limiting", "steps": [] },
        }))
        .unwrap();
        let mut app = crate::App {
            link: crate::Link::Up,
            tasks: vec![plan.task.clone()],
            ..crate::App::default()
        };
        app.modal = Some(crate::Modal::Plan {
            id: "aaaaaaaaa1".to_owned(),
            plan: Some(Box::new(plan)),
            scroll: 0,
            choice: 0,
            note: crate::input::Line::default(),
        });
        // The first tick may come before the key: it closes the box of a plan that waits no more.
        sender.send(Msg::Tick).await.unwrap();
        sender
            .send(Msg::Key(crossterm::event::KeyCode::Char('2').into()))
            .await
            .unwrap();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let mut rounds = 0;
        let app = super::session(
            &mut terminal,
            app,
            sender,
            messages,
            connect,
            editor,
            |_| {
                rounds += 1;
                if rounds > 2 {
                    super::Control::Stop
                } else {
                    super::Control::Continue
                }
            },
        )
        .await
        .unwrap();
        let notice = app.notice.unwrap_or_default();
        assert!(notice.contains("not a plan document"), "{notice}");
    }

    /// #206: with a daemon too slow to keep up, a hundred ticks queue one refresh, and
    /// a user's action (or a plan a tick opens) still reaches the daemon.
    #[test]
    fn a_slow_daemon_never_loses_a_user_action() {
        let (calls, mut call_rx) = mpsc::channel(CMD_QUEUE);
        let (refreshes, mut refresh_rx) = mpsc::channel(1);
        let mut outbox = Outbox::new(calls, refreshes);
        for _ in 0..100 {
            let reads = vec![
                Cmd::RefreshTasks,
                Cmd::RefreshApprovals,
                Cmd::Get("t1".into()),
            ];
            outbox.send(true, reads);
        }
        outbox.send(true, vec![Cmd::GetPlan("t2".into())]);
        outbox.send(false, vec![Cmd::Cancel("t1".into())]);
        assert_eq!(call_rx.try_recv().unwrap(), Cmd::GetPlan("t2".into()));
        assert_eq!(call_rx.try_recv().unwrap(), Cmd::Cancel("t1".into()));
        assert!(call_rx.try_recv().is_err(), "no refresh among the calls");
        assert_eq!(refresh_rx.try_recv().unwrap().len(), 3, "one refresh waits");
        assert!(
            refresh_rx.try_recv().is_err(),
            "the other ticks were skipped"
        );
    }

    /// #206: with the actor's queue full, sending never waits (the loop that drains the
    /// actor's messages must not block on the actor), and the calls that did not fit go
    /// later, in order, none lost.
    #[test]
    fn a_full_call_queue_never_blocks_and_keeps_the_order() {
        let (calls, mut call_rx) = mpsc::channel(2);
        let (refreshes, _refresh_rx) = mpsc::channel(1);
        let mut outbox = Outbox::new(calls, refreshes);
        let cancels: Vec<Cmd> = (0..5).map(|i| Cmd::Cancel(i.to_string())).collect();
        outbox.send(false, cancels.clone());
        assert!(outbox.waiting(), "three wait in the session");
        let mut got = Vec::new();
        while let Ok(c) = call_rx.try_recv() {
            got.push(c);
        }
        outbox.flush();
        while let Ok(c) = call_rx.try_recv() {
            got.push(c);
        }
        outbox.flush();
        while let Ok(c) = call_rx.try_recv() {
            got.push(c);
        }
        assert_eq!(got, cancels);
        assert!(!outbox.waiting());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn status_line_command_output_timeout_and_failure() {
        let out = run_status_line(
            "read -r j; echo \"got ${#j}\"; echo; echo two; echo three",
            "{}".into(),
        )
        .await
        .unwrap();
        assert_eq!(
            out,
            ["got 2", "two"],
            "stdin read, blank lines skipped, two kept"
        );
        assert_eq!(
            run_status_line("sleep 3", String::new()).await,
            Err("took longer than 1 s".to_owned())
        );
        assert!(
            run_status_line("exit 3", String::new())
                .await
                .unwrap_err()
                .starts_with("exited with")
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn status_line_command_output_timeout_and_failure() {
        let out = run_status_line("echo one& echo two& echo three", String::new())
            .await
            .unwrap();
        assert_eq!(out, ["one", "two"]);
        // R6.6 risk 10: the user's AutoRun is skipped.
        let line = run_status_line("echo %CMDCMDLINE%", String::new())
            .await
            .unwrap();
        assert!(line[0].contains("/D"), "{line:?}");
        assert_eq!(
            run_status_line("ping -n 4 127.0.0.1 >nul", String::new()).await,
            Err("took longer than 1 s".to_owned())
        );
        assert!(
            run_status_line("exit 3", String::new())
                .await
                .unwrap_err()
                .starts_with("exited with")
        );
    }
}
