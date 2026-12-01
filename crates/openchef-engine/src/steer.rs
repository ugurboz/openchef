//! Chef's orders to a running implementer attempt (D-046, R7.C2b). The service posts an
//! order on the engine's board; the attempt's turn loop takes it when its turn starts
//! or, mid-turn, interrupts the turn for it.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use tokio::sync::Notify;

/// What Chef tells an attempt to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Order {
    /// Stop the current turn and continue with this message from Chef.
    Message(String),
    /// Discard the attempt's unverified work and start the step afresh.
    Restart(String),
    /// As [`Order::Restart`], with this agent for the next attempt.
    Reassign {
        /// The configured agent's name.
        agent: String,
        /// Why.
        reason: String,
    },
}

/// Orders waiting for their attempts. A small leaf value: the lock guards one map
/// operation and is never held across `.await` (D-030).
#[derive(Debug, Default)]
pub(crate) struct Board {
    orders: Mutex<HashMap<i64, Order>>,
    wake: Notify,
}

impl Board {
    /// Leaves `order` for `attempt`, replacing an earlier one, and wakes turn loops.
    pub(crate) fn post(&self, attempt: i64, order: Order) {
        self.orders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(attempt, order);
        self.wake.notify_waiters();
    }

    /// The order for `attempt`, removing it.
    pub(crate) fn take(&self, attempt: i64) -> Option<Order> {
        self.orders
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&attempt)
    }

    /// Resolves after the next [`Board::post`].
    pub(crate) fn posted(&self) -> tokio::sync::futures::Notified<'_> {
        self.wake.notified()
    }
}
