//! `task/diff` (#601): what a task changed, as a patch.

use serde::{Deserialize, Serialize};

use crate::{Client, Error, TaskParams};

/// A task's changes; params [`TaskParams`], result [`TaskDiff`].
pub const METHOD_TASK_DIFF: &str = "task/diff";

/// What a task changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDiff {
    /// The task.
    pub task: String,
    /// The patch as git writes it; empty when the task changed no file.
    pub patch: String,
}

impl Client {
    /// What a task changed.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn diff(&self, id: &str) -> Result<TaskDiff, Error> {
        self.call(METHOD_TASK_DIFF, TaskParams { id: id.to_owned() })
            .await
    }
}
