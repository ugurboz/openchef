//! `memory/*` (#334): what Chef learned, and the `[memory] enabled` switch.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// Everything Chef's memory holds: `{}` → [`MemoryWire`].
pub const METHOD_MEMORY_LIST: &str = "memory/list";
/// Deletes one lesson: [`MemoryForgetParams`] → [`MemoryForgotten`].
pub const METHOD_MEMORY_FORGET: &str = "memory/forget";
/// Deletes every lesson and looks at no history from before now: `{}` →
/// [`MemoryForgotten`].
pub const METHOD_MEMORY_FORGET_ALL: &str = "memory/forget_all";
/// Turns the memory on or off, in `config.toml` and in the running daemon:
/// [`MemorySwitch`] → [`MemorySwitch`].
pub const METHOD_MEMORY_SET: &str = "memory/set";

/// What was learned in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LessonWire {
    /// Its id, for `memory/forget`.
    pub id: i64,
    /// The project's folder.
    pub project: String,
    /// The task that taught it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The lesson.
    pub text: String,
    /// When it was written, as RFC 3339.
    pub created_at: String,
}

/// How an agent did at one kind of work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackWire {
    /// The agent.
    pub agent: String,
    /// `bugfix`, `feature`, `refactor`, `test`, `docs` or `general`.
    pub work: String,
    /// Finished attempts.
    pub attempts: u32,
    /// Those whose work passed the step's checks.
    pub verified: u32,
    /// Blocker and major findings of their reviews.
    pub findings: u32,
}

/// What the user answered to one kind of request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerWire {
    /// The kind of request, as a permission rule (`Bash(npm test:*)`) or a tool.
    pub what: String,
    /// How often the user allowed it.
    pub allowed: u32,
    /// How often the user refused it.
    pub denied: u32,
}

/// `memory/list`'s result.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryWire {
    /// Chef's memory is on.
    pub enabled: bool,
    /// The lessons, newest first.
    #[serde(default)]
    pub lessons: Vec<LessonWire>,
    /// How the agents did, by agent and kind of work.
    #[serde(default)]
    pub agents: Vec<TrackWire>,
    /// The user's answers, the most frequent first.
    #[serde(default)]
    pub answers: Vec<AnswerWire>,
}

/// `memory/forget`'s parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryForgetParams {
    /// The lesson.
    pub id: i64,
}

/// `memory/forget`'s and `memory/forget_all`'s result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryForgotten {
    /// How many lessons were deleted.
    pub lessons: usize,
}

/// `memory/set`'s parameters and result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySwitch {
    /// Chef's memory is on.
    pub enabled: bool,
}

impl Client {
    /// Everything Chef's memory holds.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn memory_list(&self) -> Result<MemoryWire, Error> {
        self.call(METHOD_MEMORY_LIST, &serde_json::json!({})).await
    }

    /// Deletes one lesson.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn memory_forget(&self, id: i64) -> Result<MemoryForgotten, Error> {
        self.call(METHOD_MEMORY_FORGET, &MemoryForgetParams { id })
            .await
    }

    /// Deletes every lesson and looks at no history from before now.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn memory_forget_all(&self) -> Result<MemoryForgotten, Error> {
        self.call(METHOD_MEMORY_FORGET_ALL, &serde_json::json!({}))
            .await
    }

    /// Turns Chef's memory on or off.
    ///
    /// # Errors
    ///
    /// When the call fails or `config.toml` cannot be written.
    pub async fn memory_set(&self, enabled: bool) -> Result<MemorySwitch, Error> {
        self.call(METHOD_MEMORY_SET, &MemorySwitch { enabled })
            .await
    }
}
