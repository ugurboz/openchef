//! Every engine event, persisted to the task's `events.jsonl` (for `logs` and late
//! viewers) and fanned out to live subscribers. Each task has its own lock, so one
//! task's viewers never slow another task's engine.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openchef_core::TaskId;
use tokio::sync::mpsc;

use crate::events::{Event, Sink};

/// How far a slow viewer may fall behind before it is cut off; the engine never waits
/// for viewers.
pub const SUBSCRIBER_BUFFER: usize = 1024;

/// Reports a failure to write the log; the event still reaches live viewers.
pub type OnFail = Arc<dyn Fn(String) + Send + Sync>;

/// One viewer of a task's events.
#[derive(Debug)]
pub struct Subscription {
    /// Events in order; ends (`None`) when the subscription ends.
    pub rx: mpsc::Receiver<Event>,
    task: TaskId,
    id: u64,
    lagged: Arc<AtomicBool>,
}

impl Subscription {
    /// Whether it ended because the viewer could not keep up. The viewer can watch
    /// again from the start: the log has everything.
    #[must_use]
    pub fn lagged(&self) -> bool {
        self.lagged.load(Ordering::SeqCst)
    }
}

struct Subscriber {
    id: u64,
    tx: mpsc::Sender<Event>,
    lagged: Arc<AtomicBool>,
}

/// One task's log file and subscribers.
#[derive(Default)]
struct TaskLog {
    file: Option<File>,
    /// Bytes in the file: taken from its size once (no scan, also after a restart)
    /// and kept up to date. A reader stops there, so a line being written is not read
    /// half.
    len: Option<u64>,
    subs: Vec<Subscriber>,
}

/// The event logs of all tasks. Locks are leaf values, never held across `.await`.
pub struct EventLog {
    dir: PathBuf,
    on_fail: OnFail,
    tasks: Mutex<HashMap<TaskId, Arc<Mutex<TaskLog>>>>,
    next: Mutex<u64>,
}

impl std::fmt::Debug for EventLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventLog")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl EventLog {
    /// Logs below `dir` (`~/.openchef/sessions`): `<dir>/<task>/events.jsonl`.
    #[must_use]
    pub fn new(dir: PathBuf, on_fail: OnFail) -> Self {
        Self {
            dir,
            on_fail,
            tasks: Mutex::new(HashMap::new()),
            next: Mutex::new(0),
        }
    }

    /// Where a task's log is.
    #[must_use]
    pub fn path(&self, task: &TaskId) -> PathBuf {
        self.dir.join(task.as_str()).join("events.jsonl")
    }

    fn log(&self, task: &TaskId) -> Arc<Mutex<TaskLog>> {
        Arc::clone(lock(&self.tasks).entry(task.clone()).or_default())
    }

    fn append(&self, task: &TaskId, l: &mut TaskLog, line: &[u8]) -> Result<(), String> {
        if l.file.is_none() {
            let path = self.path(task);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("create event log directory: {e}"))?;
            }
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .open(&path)
                .map_err(|e| format!("open event log: {e}"))?;
            l.len = Some(terminate_last_line(&mut file)?);
            l.file = Some(file);
        }
        let Some(file) = l.file.as_mut() else {
            return Ok(());
        };
        let mut buf = line.to_vec();
        buf.push(b'\n');
        // One unbuffered append into the page cache (no fsync) under the task's lock:
        // writing here keeps "replay up to len, then live" exact; a writer task would
        // have to carry that ordering across a channel.
        file.write_all(&buf)
            .map_err(|e| format!("write event log: {e}"))?;
        l.len = Some(l.len.unwrap_or(0) + buf.len() as u64);
        Ok(())
    }

    /// The task's past events (with `replay`) and a subscription to new ones: no event
    /// is missed or delivered twice. The subscription is registered under the task's
    /// lock together with the log's length; the log is read outside the lock, up to
    /// that length, so a long replay never holds up the engine.
    ///
    /// # Errors
    ///
    /// When the log cannot be read.
    pub fn subscribe(
        &self,
        task: &TaskId,
        replay: bool,
    ) -> Result<(Vec<Event>, Subscription), String> {
        let path = self.path(task);
        let (tx, rx) = mpsc::channel(SUBSCRIBER_BUFFER);
        let lagged = Arc::new(AtomicBool::new(false));
        let id = {
            let mut n = lock(&self.next);
            *n += 1;
            *n
        };
        let log = self.log(task);
        let up_to = {
            let mut l = lock(&log);
            let len = known_len(&mut l, &path)?;
            l.subs.push(Subscriber {
                id,
                tx,
                lagged: Arc::clone(&lagged),
            });
            len
        };
        let sub = Subscription {
            rx,
            task: task.clone(),
            id,
            lagged,
        };
        if !replay {
            return Ok((Vec::new(), sub));
        }
        match read_log(&path, up_to, |_| true) {
            Ok(past) => Ok((past, sub)),
            Err(e) => {
                self.unsubscribe(&sub);
                Err(e)
            }
        }
    }

    /// The task's events so far that `keep` wants, without subscribing (the report,
    /// §21.4). Only the kept events are held, so a long log of agent output is read
    /// through, not loaded. The length is taken under the task's lock, so a line being
    /// written is not read half.
    ///
    /// # Errors
    ///
    /// When the log cannot be read.
    pub fn history(&self, task: &TaskId, keep: fn(&Event) -> bool) -> Result<Vec<Event>, String> {
        let path = self.path(task);
        let log = self.log(task);
        let up_to = known_len(&mut lock(&log), &path)?;
        read_log(&path, up_to, keep)
    }

    /// Ends a subscription.
    pub fn unsubscribe(&self, sub: &Subscription) {
        lock(&self.log(&sub.task)).subs.retain(|s| s.id != sub.id);
    }

    /// Whether anyone watches the task live.
    #[must_use]
    pub fn watched(&self, task: &TaskId) -> bool {
        !lock(&self.log(task)).subs.is_empty()
    }

    /// Releases a finished task's log file; a later event reopens it.
    pub fn close_task(&self, task: &TaskId) {
        lock(&self.log(task)).file = None;
    }

    /// Ends every subscription and closes every log.
    pub fn close(&self) {
        let logs: Vec<Arc<Mutex<TaskLog>>> = lock(&self.tasks).drain().map(|(_, l)| l).collect();
        for l in logs {
            let mut l = lock(&l);
            l.file = None;
            l.subs.clear();
        }
    }
}

impl Sink for EventLog {
    /// Append, then fan out, under the task's lock.
    fn publish(&self, event: Event) {
        let line = match serde_json::to_vec(&event) {
            Ok(l) => l,
            Err(e) => return (self.on_fail)(format!("encode event: {e}")),
        };
        let log = self.log(&event.task);
        let mut l = lock(&log);
        if let Err(e) = self.append(&event.task, &mut l, &line) {
            (self.on_fail)(e);
        }
        l.subs.retain(|s| match s.tx.try_send(event.clone()) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                s.lagged.store(true, Ordering::SeqCst);
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        });
    }
}

/// Ends a line a crash cut short, so the next event starts its own line instead of
/// merging into the broken one (which `read_log` skips). Returns the file's length.
fn terminate_last_line(file: &mut File) -> Result<u64, String> {
    let len = file
        .metadata()
        .map_err(|e| format!("stat event log: {e}"))?
        .len();
    if len == 0 {
        return Ok(0);
    }
    let mut last = [0_u8; 1];
    file.seek(SeekFrom::Start(len - 1))
        .and_then(|_| file.read_exact(&mut last))
        .map_err(|e| format!("read event log: {e}"))?;
    if last[0] != b'\n' {
        file.write_all(b"\n")
            .map_err(|e| format!("write event log: {e}"))?;
        return Ok(len + 1);
    }
    Ok(len)
}

/// The log's length in bytes, from the file's size the first time (#206: no scan of
/// the whole log after a restart).
fn known_len(l: &mut TaskLog, path: &Path) -> Result<u64, String> {
    if let Some(n) = l.len {
        return Ok(n);
    }
    let n = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => return Err(format!("stat event log: {e}")),
    };
    l.len = Some(n);
    Ok(n)
}

/// The events in the first `up_to` bytes that `keep` wants; lines that do not decode
/// (cut short by a crash) are skipped.
fn read_log(path: &Path, up_to: u64, keep: fn(&Event) -> bool) -> Result<Vec<Event>, String> {
    let f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("open event log: {e}")),
    };
    let mut out = Vec::new();
    for line in BufReader::new(f.take(up_to)).split(b'\n') {
        let line = line.map_err(|e| format!("read event log: {e}"))?;
        if let Ok(ev) = serde_json::from_slice::<Event>(&line)
            && keep(&ev)
        {
            out.push(ev);
        }
    }
    Ok(out)
}
