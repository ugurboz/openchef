//! What an ACP agent of the registry says of itself when OpenChef shakes hands with it
//! (D-095): signed in or not, its version, models and prompt capabilities. Shared by
//! `doctor`, `init` and the daemon (#575), so each says the same of an agent.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::acp_registry::Found;

/// What a check says first of a program that did not shake hands.
pub const NOT_ACP: &str = "does not answer as an ACP agent";

/// An agent of the ACP registry installed here (D-095).
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of one handshake"
)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgent {
    /// The registry id: its runtime name.
    pub id: String,
    /// Its display name.
    pub name: String,
    /// The executable that will be started.
    pub path: PathBuf,
    /// The arguments that start its ACP server.
    pub args: Vec<String>,
    /// Its handshake: signed in, its version and models (D-095); absent when it did not
    /// answer as an ACP agent, with why in `problem`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// `session/new` worked: it is signed in, or needs no account.
    #[serde(default)]
    pub signed_in: bool,
    /// The models its session offers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Why it cannot be used, in its own words when it gave them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Its prompts take audio (`promptCapabilities`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub audio: bool,
    /// Its prompts take images (`promptCapabilities`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub image: bool,
    /// Signed in, but its session has no mode that asks before edits and commands: it
    /// runs only confined, never as Chef (#538, D-102).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confined_only: bool,
}

impl AcpAgent {
    /// The agent as found, before any handshake.
    #[must_use]
    pub fn found(f: Found) -> Self {
        Self {
            id: f.agent.id,
            name: f.agent.name,
            path: f.path,
            args: f.agent.args,
            version: None,
            signed_in: false,
            models: Vec::new(),
            problem: None,
            audio: false,
            image: false,
            confined_only: false,
        }
    }

    /// Shakes hands with the agent in an empty folder (D-095): no prompt, nothing spent.
    /// Each step may take `wait`.
    pub async fn check(f: Found, wait: Duration) -> Self {
        let mut a = Self::found(f);
        let dir = std::env::temp_dir().join(format!(
            "openchef-acp-probe-{}-{}",
            std::process::id(),
            a.id
        ));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            a.problem = Some(format!("no folder for the handshake: {e}"));
            return a;
        }
        let env: Vec<(String, String)> = std::env::vars().collect();
        let got = openchef_runtime::acp::probe(&a.path, &a.args, &dir, env, wait).await;
        // An empty folder left behind is harmless; the next check reuses its name.
        drop(std::fs::remove_dir_all(&dir));
        match got {
            Ok(p) => {
                a.version = p.version;
                a.signed_in = p.signed_in;
                a.models = p.models;
                a.problem = p.problem;
                a.audio = p.audio;
                a.image = p.image;
                a.confined_only = p.signed_in && !p.asks;
            }
            Err(e) => a.problem = Some(format!("{NOT_ACP}: {e}")),
        }
        a
    }
}
