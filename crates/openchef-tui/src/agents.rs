//! The running agents the centre shows (R6.7a, D-045): one per running attempt of the
//! tasks the TUI follows, each with its own event stream.

use openchef_api::{AttemptWire, TaskDetail};

use crate::app::App;
use crate::transcript::Transcript;

/// The most agents the grid shows at once; the rest are counted.
pub const GRID_MAX: usize = 4;

/// One running attempt, as the centre draws it.
#[derive(Debug, Clone, Copy)]
pub struct Agent<'a> {
    /// The task it works for.
    pub task: &'a TaskDetail,
    /// The attempt.
    pub attempt: &'a AttemptWire,
    /// Its events; `None` until the first one arrives.
    pub stream: Option<&'a Transcript>,
}

impl Agent<'_> {
    /// `runtime · model`, or the agent's name when an older daemon sent neither.
    #[must_use]
    pub fn label(&self) -> String {
        let a = self.attempt;
        match (a.runtime.is_empty(), a.model.is_empty()) {
            (true, _) => a.agent.clone(),
            (false, true) => a.runtime.clone(),
            (false, false) => format!("{} · {}", a.runtime, a.model),
        }
    }

    /// Where it is: `task › step N › role` (`plan` for step 0).
    #[must_use]
    pub fn place(&self) -> String {
        let a = self.attempt;
        let step = if a.step == 0 {
            "plan".to_owned()
        } else {
            let total = self.task.steps.len();
            if total > 0 {
                format!("step {}/{total}", a.step)
            } else {
                format!("step {}", a.step)
            }
        };
        format!("{} › {step} › {}", self.task.task.id, a.role)
    }
}

/// Whether an attempt is still working.
#[must_use]
pub fn running(a: &AttemptWire) -> bool {
    a.status == "running"
}

impl App {
    /// The running agents, oldest first, so cells keep their place as others start.
    #[must_use]
    pub fn agents(&self) -> Vec<Agent<'_>> {
        let mut all: Vec<Agent<'_>> = self
            .details
            .values()
            .flat_map(|d| {
                d.attempts
                    .iter()
                    .filter(|a| running(a))
                    .map(move |a| Agent {
                        task: d,
                        attempt: a,
                        stream: self.streams.get(&a.id),
                    })
            })
            .collect();
        all.sort_by(|x, y| {
            x.attempt
                .started_at
                .cmp(&y.attempt.started_at)
                .then(x.attempt.id.cmp(&y.attempt.id))
        });
        all
    }

    /// The focused agent's index, kept inside the list.
    #[must_use]
    pub fn cell_index(&self, count: usize) -> usize {
        self.cell.min(count.saturating_sub(1))
    }
}
