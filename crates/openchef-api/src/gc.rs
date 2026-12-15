//! `gc/run` (#252): prunes what finished tasks left behind.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Prunes finished tasks older than the retention window: [`GcParams`] → [`GcResult`].
pub const METHOD_GC_RUN: &str = "gc/run";

/// `gc/run`'s parameters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcParams {
    /// Only report what would be removed.
    #[serde(default)]
    pub dry_run: bool,
}

/// A worktree kept, with why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcKept {
    /// The task.
    pub task: String,
    /// Why it stayed.
    pub why: String,
}

/// `gc/run`'s result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcResult {
    /// The retention window in days; 0 keeps everything.
    pub days: u32,
    /// It only reported.
    pub dry_run: bool,
    /// The finished tasks older than the window.
    pub tasks: Vec<String>,
    /// Folders and files removed: worktrees, shadows, event logs, Chef's old logs.
    pub removed: Vec<String>,
    /// What stayed, with why.
    pub kept: Vec<GcKept>,
    /// Table rows removed, by table.
    pub rows: std::collections::BTreeMap<String, u64>,
}

impl Client {
    /// Prunes what finished tasks left behind, or only reports it.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn gc(&self, p: GcParams) -> Result<GcResult, Error> {
        self.call(METHOD_GC_RUN, &p).await
    }
}
