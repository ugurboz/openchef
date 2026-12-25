//! Chef's orders to a running implementer attempt (D-046, R7.C2b). The service posts an
//! order on the engine's board; the attempt's turn loop takes it when its turn starts
//! or, mid-turn, interrupts the turn for it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use openchef_core::TaskId;
use tokio::sync::Notify;

/// What Chef tells an attempt to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// Stop the current turn and continue with this message from Chef.
    Message(String),
    /// Discard the attempt's unverified work and start the step afresh.
    Restart(String),
    /// The task moved into the OS sandbox (D-085): the session continues there,
    /// resumed with its work, and this says why.
    Confine(String),
    /// As [`Order::Restart`], with this agent for the next attempt.
    Reassign {
        /// The configured agent's name.
        agent: String,
        /// Why.
        reason: String,
        /// The model Chef chose for it (D-092), as `runtime:model`; the service keeps
        /// it only where the user pinned no model, and passes on the model alone.
        model: Option<String>,
    },
}

/// Orders waiting for their attempts. A small leaf value: the lock guards one map
/// operation and is never held across `.await` (D-030).
#[derive(Debug, Default)]
pub(crate) struct Board {
    state: Mutex<State>,
    wake: Notify,
}

#[derive(Debug, Default)]
struct State {
    orders: HashMap<i64, Order>,
    /// Attempts whose task moved into the sandbox, with why. Kept apart: neither a later
    /// order nor a hold may leave an open session unconfined (D-085).
    confine: HashMap<i64, String>,
    /// Attempts past implementing (their step is being reviewed): no other order reaches
    /// them.
    held: HashSet<i64>,
    /// Chef's advice for a stopped step's next attempt (D-108).
    /// shortcut: kept in memory, so a daemon restart in between loses it; a column would
    /// keep it.
    advice: HashMap<(TaskId, u32), String>,
}

impl Board {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Leaves `order` for `attempt`, replacing an earlier one, and wakes turn loops;
    /// `false` while the attempt is held, when nothing but [`Order::Confine`] is left.
    pub(crate) fn post(&self, attempt: i64, order: Order) -> bool {
        {
            let mut s = self.state();
            if let Order::Confine(reason) = order {
                s.confine.insert(attempt, reason);
            } else if s.held.contains(&attempt) {
                return false;
            } else {
                s.orders.insert(attempt, order);
            }
        }
        self.wake.notify_waiters();
        true
    }

    /// The order for `attempt`, removing it; while the attempt is held only
    /// [`Order::Confine`], which comes before any other.
    pub(crate) fn take(&self, attempt: i64) -> Option<Order> {
        let mut s = self.state();
        if let Some(reason) = s.confine.remove(&attempt) {
            return Some(Order::Confine(reason));
        }
        if s.held.contains(&attempt) {
            return None;
        }
        s.orders.remove(&attempt)
    }

    /// Leaves Chef's `text` for the next attempt at `step` of `task`.
    pub(crate) fn advise(&self, task: &TaskId, step: u32, text: String) {
        self.state().advice.insert((task.clone(), step), text);
    }

    /// Chef's advice for `step` of `task`, removing it.
    pub(crate) fn advice(&self, task: &TaskId, step: u32) -> Option<String> {
        self.state().advice.remove(&(task.clone(), step))
    }

    /// Drops what is left for an attempt that ended.
    pub(crate) fn clear(&self, attempt: i64) {
        let mut s = self.state();
        s.orders.remove(&attempt);
        s.confine.remove(&attempt);
        s.held.remove(&attempt);
    }

    /// Keeps orders away from `attempt` until the guard drops: its implementing is over
    /// (review and fix turns), so a restart or a reassignment would be lost there. The
    /// move into the sandbox still reaches it.
    pub(crate) fn hold(self: &Arc<Self>, attempt: i64) -> Hold {
        let mut s = self.state();
        s.held.insert(attempt);
        s.orders.remove(&attempt);
        drop(s);
        Hold {
            board: Arc::clone(self),
            attempt,
        }
    }

    /// Resolves after the next [`Board::post`].
    pub(crate) fn posted(&self) -> tokio::sync::futures::Notified<'_> {
        self.wake.notified()
    }
}

/// Releases a [`Board::hold`].
pub(crate) struct Hold {
    board: Arc<Board>,
    attempt: i64,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.board.state().held.remove(&self.attempt);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{Board, Order};

    #[test]
    fn a_held_attempt_takes_no_orders() {
        let b = Arc::new(Board::default());
        assert!(b.post(1, Order::Message("a".into())));
        let hold = b.hold(1);
        assert_eq!(b.take(1), None, "held, and what was left is dropped");
        assert!(!b.post(1, Order::Restart("r".into())), "refused while held");
        drop(hold);
        assert!(b.post(1, Order::Restart("r".into())));
        b.clear(1);
        assert_eq!(b.take(1), None, "an ended attempt keeps nothing");
    }

    #[test]
    fn the_move_into_the_sandbox_is_never_lost() {
        let b = Arc::new(Board::default());
        let confine = || Order::Confine("r".into());
        assert!(b.post(1, confine()));
        assert!(b.post(1, Order::Message("a".into())));
        assert_eq!(
            b.take(1),
            Some(confine()),
            "a later order does not replace it"
        );
        assert_eq!(b.take(1), Some(Order::Message("a".into())));
        assert!(b.post(1, confine()));
        let _hold = b.hold(1);
        assert_eq!(b.take(1), Some(confine()), "left before the review");
        assert!(b.post(1, confine()), "during it");
        assert_eq!(b.take(1), Some(confine()));
        assert!(b.post(1, confine()));
        b.clear(1);
        assert_eq!(b.take(1), None);
    }
}
