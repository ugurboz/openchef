//! Keeps the machine awake while at least one task works (§21.1, R7.3, D-109).
//!
//! One actor (D-030) owns the single keep-awake hold. Every task status event asks it to
//! count again; it reads the tasks that need the machine from the store, so a
//! coalesced or repeated event can never leave the count wrong (D-050). It takes the
//! hold when the count leaves zero and drops it at zero or when the daemon stops.

use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::sync::Arc;

use openchef_core::TaskStatus;
use openchef_engine::{Event, EventKind, Sink};
use openchef_store::{Store, TaskFilter};
use tokio::sync::{mpsc, oneshot};

/// Holds the machine awake until dropped.
pub(crate) trait Hold: Send {
    /// Why the hold stopped on its own, or `None` while it holds.
    fn ended(&self) -> Option<String>;
}

impl Hold for openchef_procs::AwakeGuard {
    fn ended(&self) -> Option<String> {
        openchef_procs::AwakeGuard::ended(self)
    }
}

/// Takes a hold; the error says why the machine cannot be kept awake.
pub(crate) type Acquire = Arc<dyn Fn() -> Result<Box<dyn Hold>, String> + Send + Sync>;

/// Counts the tasks that need the machine awake now.
pub(crate) type Count =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<usize, String>> + Send>> + Send + Sync>;

/// The platform's keep-awake (`caffeinate`, `systemd-inhibit`, `SetThreadExecutionState`).
pub(crate) fn system_hold() -> Acquire {
    Arc::new(|| {
        openchef_procs::keep_awake()
            .map(|g| Box::new(g) as Box<dyn Hold>)
            .map_err(|e| e.to_string())
    })
}

/// Counts from the store.
pub(crate) fn store_count(store: Store) -> Count {
    Arc::new(move || {
        let store = store.clone();
        Box::pin(async move {
            let tasks = store
                .tasks(TaskFilter {
                    active: true,
                    limit: None,
                })
                .await
                .map_err(|e| e.to_string())?;
            Ok(tasks
                .iter()
                .filter(|t| needs_awake(t.unattended, t.status))
                .count())
        })
    })
}

/// Whether a task keeps the machine awake: any task while an engine loop drives it
/// (D-109), and an unattended one while it waits for a quota reset to resume on its own
/// (D-050). A plan awaiting approval or a task needing attention waits for the user.
pub(crate) const fn needs_awake(unattended: bool, status: TaskStatus) -> bool {
    match status {
        TaskStatus::Planning | TaskStatus::Running | TaskStatus::Reviewing => true,
        TaskStatus::WaitingQuota => unattended,
        TaskStatus::AwaitingApproval
        | TaskStatus::NeedsAttention
        | TaskStatus::Done
        | TaskStatus::Failed
        | TaskStatus::Cancelled => false,
    }
}

enum Command {
    /// Count again; `done` is told once the hold matches the count.
    Recount { done: Option<oneshot::Sender<()>> },
    /// Drop the hold and end.
    Stop(oneshot::Sender<()>),
}

/// The keep-awake actor's handle. Cheap to clone.
#[derive(Clone)]
pub(crate) struct KeepAwake {
    tx: mpsc::Sender<Command>,
}

/// Room for a few commands; a status event that finds the queue full drops its recount,
/// because a recount already queued reads the store after that event's change.
const QUEUE: usize = 8;

impl KeepAwake {
    /// Starts the actor; it holds nothing until the first recount.
    pub(crate) fn start(count: Count, acquire: Acquire) -> Self {
        let (tx, rx) = mpsc::channel(QUEUE);
        let actor = Actor {
            count,
            acquire,
            hold: None,
            failed: false,
        };
        drop(tokio::spawn(actor.run(rx)));
        Self { tx }
    }

    /// A sink that recounts on every task status event.
    pub(crate) fn tap(&self) -> AwakeTap {
        AwakeTap(self.tx.clone())
    }

    /// Counts again and waits until the hold matches (after recovering tasks, tests).
    pub(crate) async fn recount(&self) {
        let (done, wait) = oneshot::channel();
        if self
            .tx
            .send(Command::Recount { done: Some(done) })
            .await
            .is_ok()
        {
            // An error means the actor ended; it holds nothing then.
            let _ended = wait.await;
        }
    }

    /// Drops the hold and ends the actor (daemon stop).
    pub(crate) async fn stop(&self) {
        let (done, wait) = oneshot::channel();
        if self.tx.send(Command::Stop(done)).await.is_ok() {
            // An error means the actor already ended, holding nothing.
            let _ended = wait.await;
        }
    }
}

/// Asks the actor to recount on task status events.
pub(crate) struct AwakeTap(mpsc::Sender<Command>);

impl Sink for AwakeTap {
    fn publish(&self, ev: Event) {
        if ev.kind == EventKind::TaskStatus {
            // Full: a queued recount reads the store after this change. Closed: the
            // daemon is stopping and holds nothing.
            let _queued = self.0.try_send(Command::Recount { done: None });
        }
    }
}

struct Actor {
    count: Count,
    acquire: Acquire,
    hold: Option<Box<dyn Hold>>,
    /// Taking the hold failed or it ended; not retried until the count reaches zero,
    /// so a missing helper is logged once per busy period.
    failed: bool,
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Command::Recount { done } => {
                    self.recount().await;
                    if let Some(done) = done {
                        // The caller may have stopped waiting.
                        let _told = done.send(());
                    }
                }
                Command::Stop(done) => {
                    self.hold = None;
                    // The caller may have stopped waiting.
                    let _told = done.send(());
                    return;
                }
            }
        }
        // Every handle is gone (the daemon is exiting): dropping self releases the hold.
    }

    async fn recount(&mut self) {
        let n = match (self.count)().await {
            Ok(n) => n,
            Err(e) => {
                log(&format!("keep-awake: count tasks: {e}"));
                return;
            }
        };
        if let Some(why) = self.hold.as_ref().and_then(|h| h.ended()) {
            log(&format!("keep-awake: {why}; the machine may sleep"));
            self.hold = None;
            self.failed = true;
        }
        if n == 0 {
            self.hold = None;
            self.failed = false;
            return;
        }
        if self.hold.is_none() && !self.failed {
            match (self.acquire)() {
                Ok(h) => self.hold = Some(h),
                Err(e) => {
                    log(&format!(
                        "keep-awake: {e}; tasks run, but the machine may sleep"
                    ));
                    self.failed = true;
                }
            }
        }
    }
}

fn log(line: &str) {
    // The daemon log is best effort.
    let _logged = writeln!(std::io::stderr(), "{line}");
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use openchef_core::TaskId;
    use time::OffsetDateTime;

    use super::*;

    /// Fake tasks and a fake backend that counts holds taken and released.
    #[derive(Default)]
    struct Fake {
        tasks: Mutex<Vec<(bool, TaskStatus)>>,
        taken: AtomicUsize,
        released: Arc<AtomicUsize>,
        fail: std::sync::atomic::AtomicBool,
    }

    struct FakeHold(Arc<AtomicUsize>);

    impl Hold for FakeHold {
        fn ended(&self) -> Option<String> {
            None
        }
    }

    impl Drop for FakeHold {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Fake {
        fn set(&self, i: usize, status: TaskStatus) {
            self.tasks.lock().unwrap()[i].1 = status;
        }

        fn counts(&self) -> (usize, usize) {
            (
                self.taken.load(Ordering::SeqCst),
                self.released.load(Ordering::SeqCst),
            )
        }
    }

    fn start(fake: &Arc<Fake>) -> KeepAwake {
        let count: Count = {
            let fake = Arc::clone(fake);
            Arc::new(move || {
                let n = fake
                    .tasks
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(u, s)| needs_awake(*u, *s))
                    .count();
                Box::pin(async move { Ok(n) })
            })
        };
        let acquire: Acquire = {
            let fake = Arc::clone(fake);
            Arc::new(move || {
                if fake.fail.load(Ordering::SeqCst) {
                    return Err("systemd-inhibit not found on PATH".to_owned());
                }
                fake.taken.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(FakeHold(Arc::clone(&fake.released))) as Box<dyn Hold>)
            })
        };
        KeepAwake::start(count, acquire)
    }

    fn status_event() -> Event {
        Event::new(
            &TaskId::generate().unwrap(),
            OffsetDateTime::UNIX_EPOCH,
            EventKind::TaskStatus,
        )
    }

    /// R7.3: one hold for two unattended tasks, released only after both finish.
    #[tokio::test]
    async fn one_guard_for_two_tasks_released_after_both() {
        let fake = Arc::new(Fake::default());
        *fake.tasks.lock().unwrap() = vec![
            (true, TaskStatus::AwaitingApproval),
            (true, TaskStatus::AwaitingApproval),
            (false, TaskStatus::WaitingQuota),
        ];
        let awake = start(&fake);
        awake.recount().await;
        assert_eq!(
            fake.counts(),
            (0, 0),
            "an attended wait keeps nothing awake"
        );

        fake.set(0, TaskStatus::Running);
        awake.recount().await;
        fake.set(1, TaskStatus::Running);
        awake.recount().await;
        assert_eq!(fake.counts(), (1, 0), "one hold for both tasks");

        fake.set(0, TaskStatus::WaitingQuota);
        awake.recount().await;
        fake.set(0, TaskStatus::Done);
        awake.recount().await;
        assert_eq!(fake.counts(), (1, 0), "still held for the second task");

        fake.set(1, TaskStatus::NeedsAttention);
        awake.recount().await;
        assert_eq!(fake.counts(), (1, 1), "released after both");

        fake.set(1, TaskStatus::Running);
        awake.recount().await;
        assert_eq!(fake.counts(), (2, 1), "taken again for new work");
        awake.stop().await;
        assert_eq!(fake.counts(), (2, 2), "released when the daemon stops");
    }

    /// Status events reach the actor through the tap; other events do not recount.
    #[tokio::test]
    async fn tap_recounts_on_status_events() {
        let fake = Arc::new(Fake::default());
        *fake.tasks.lock().unwrap() = vec![(true, TaskStatus::Running)];
        let awake = start(&fake);
        let tap = awake.tap();
        let mut other = status_event();
        other.kind = EventKind::Notice;
        tap.publish(other);
        awake.recount().await;
        assert_eq!(fake.counts(), (1, 0));
        fake.set(0, TaskStatus::Cancelled);
        tap.publish(status_event());
        // Commands are handled in order: once this recount is done, so is the tap's.
        awake.recount().await;
        assert_eq!(fake.counts(), (1, 1));
    }

    /// A missing helper is tried once per busy period, and the tasks run regardless.
    #[tokio::test]
    async fn unavailable_keep_awake_is_retried_after_idle() {
        let fake = Arc::new(Fake::default());
        fake.fail.store(true, Ordering::SeqCst);
        *fake.tasks.lock().unwrap() = vec![(true, TaskStatus::Running)];
        let awake = start(&fake);
        awake.recount().await;
        fake.fail.store(false, Ordering::SeqCst);
        awake.recount().await;
        assert_eq!(fake.counts(), (0, 0), "not retried while busy");
        fake.set(0, TaskStatus::Done);
        awake.recount().await;
        fake.set(0, TaskStatus::Running);
        awake.recount().await;
        assert_eq!(fake.counts(), (1, 0), "retried in the next busy period");
        awake.stop().await;
    }

    /// D-109: work holds the machine whoever watches; a quota wait only with nobody there.
    #[test]
    fn working_tasks_need_awake() {
        let awake = |unattended| -> Vec<_> {
            TaskStatus::ALL
                .iter()
                .filter(|s| needs_awake(unattended, **s))
                .map(|s| s.as_str())
                .collect()
        };
        assert_eq!(awake(false), ["planning", "running", "reviewing"]);
        assert_eq!(
            awake(true),
            ["planning", "running", "reviewing", "waiting_quota"]
        );
    }
}
