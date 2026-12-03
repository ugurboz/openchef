//! `project/find` (R7.P, D-053): the projects a request names, from OpenChef's memory
//! (folders tasks ran in) and from the project folders on disk, best first.

use serde::{Deserialize, Serialize};

use crate::{Client, Error};

/// The projects a text names; an empty text lists the remembered ones.
pub const METHOD_PROJECT_FIND: &str = "project/find";

/// `project/find`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindProjectParams {
    /// The user's request, or a project's name; empty lists the remembered projects.
    pub text: String,
    /// The folder the user is in, which is never offered.
    #[serde(default)]
    pub cwd: String,
}

/// One project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectWire {
    /// Its folder, absolute.
    pub path: String,
    /// The folder's name.
    pub name: String,
    /// How many tasks ran there; 0 for a project only found on disk.
    #[serde(default)]
    pub tasks: u32,
    /// When the last task there started (RFC 3339), if any did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used: Option<String>,
}

/// `project/find`'s result: best match first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectsWire {
    /// The projects.
    pub projects: Vec<ProjectWire>,
}

impl Client {
    /// The projects `text` names, seen from `cwd`; an empty text lists the remembered
    /// projects, most recent first.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn find_projects(&self, params: &FindProjectParams) -> Result<ProjectsWire, Error> {
        self.call(METHOD_PROJECT_FIND, params).await
    }
}
