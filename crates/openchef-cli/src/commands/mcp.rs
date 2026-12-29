//! `openchef mcp ask-user`: the stdio MCP server agents' CLIs start (D-024). It is
//! hidden: OpenChef runs it, people do not.

use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::sync::Arc;

use openchef_api::mcp::{Asker, Tools, serve, serve_tools};
use openchef_api::{AskParams, Client};
use openchef_config::Paths;
use openchef_runtime::BoxFuture;
use openchef_runtime::linerpc::RpcError;
use tokio_util::sync::CancellationToken;

use crate::cli::AskUserArgs;
use crate::commands::daemon::client_runtime;
use crate::{Deps, exit};

/// The client name the daemon sees for questions.
const MCP_CLIENT_NAME: &str = "openchef-mcp";

type Stdio = (
    Box<dyn std::io::Read + Send>,
    Box<dyn std::io::Write + Send>,
);

fn stdio(deps: &Deps) -> Stdio {
    match &deps.mcp_stdio {
        Some(stdio) => stdio(),
        None => (Box::new(std::io::stdin()), Box::new(std::io::stdout())),
    }
}

pub(crate) fn ask_user(deps: &Deps, paths: &Paths, args: &AskUserArgs) -> anyhow::Result<i32> {
    let (reader, writer) = stdio(deps);
    let asker = Arc::new(DaemonAsker {
        socket: paths.socket.clone(),
        task: args.task.clone(),
        agent: args.agent.clone(),
        // The daemon hands its servers an ask-only token (D-048); without one (a person
        // running it by hand) the user's token file is used.
        token: std::env::var(openchef_api::ASK_TOKEN_ENV)
            .ok()
            .filter(|t| !t.is_empty()),
    });
    client_runtime()?.block_on(serve(reader, writer, asker, env!("CARGO_PKG_VERSION")))?;
    Ok(exit::OK)
}

/// Sends each question to the daemon's queue on its own connection, so a daemon
/// restart between questions does not break the server.
struct DaemonAsker {
    socket: PathBuf,
    task: String,
    agent: String,
    token: Option<String>,
}

impl Asker for DaemonAsker {
    fn ask(
        &self,
        question: String,
        options: Vec<String>,
        cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<Option<String>, String>> {
        let socket = self.socket.clone();
        let token = self.token.clone();
        let params = AskParams {
            task: self.task.clone(),
            agent: self.agent.clone(),
            question,
            options,
        };
        Box::pin(async move {
            let dialled = match token {
                Some(t) => Client::dial_with_token(&socket, MCP_CLIENT_NAME, t).await,
                None => Client::dial(&socket, MCP_CLIENT_NAME).await,
            };
            let c = dialled.map_err(|e| format!("reach the daemon: {e}"))?;
            // Closing the connection is what tells the daemon the agent stopped
            // waiting: it withdraws the question.
            let asked = tokio::select! {
                r = c.ask(&params) => Some(r),
                () = cancel.cancelled() => None,
            };
            c.close();
            match asked {
                Some(Ok(r)) => Ok(r.answer),
                Some(Err(e)) => Err(format!("ask: {e}")),
                None => Err("the agent stopped waiting".to_owned()),
            }
        })
    }
}

/// `openchef mcp turn-ends`: answers Claude Code's hook from the call it hands over; the
/// daemon has already decided.
pub(crate) fn turn_ends(deps: &Deps) -> anyhow::Result<i32> {
    let (mut reader, mut writer) = stdio(deps);
    let mut call = String::new();
    reader.read_to_string(&mut call)?;
    writeln!(writer, "{}", openchef_api::turn_ends(&call))?;
    Ok(exit::OK)
}

/// `openchef mcp chef`: Chef's tools, each forwarded to the daemon's `chef/act` with
/// the Chef-only token the daemon put in the environment (D-048).
pub(crate) fn chef(deps: &Deps, paths: &Paths) -> anyhow::Result<i32> {
    let (reader, writer) = stdio(deps);
    let Some(token) = std::env::var(openchef_api::CHEF_TOKEN_ENV)
        .ok()
        .filter(|t| !t.is_empty())
    else {
        anyhow::bail!("only the daemon starts Chef's tool server");
    };
    let tools = Arc::new(ChefTools {
        socket: paths.socket.clone(),
        token,
    });
    client_runtime()?.block_on(serve_tools(
        reader,
        writer,
        tools,
        env!("CARGO_PKG_VERSION"),
    ))?;
    Ok(exit::OK)
}

struct ChefTools {
    socket: PathBuf,
    token: String,
}

impl Tools for ChefTools {
    fn list(&self) -> Vec<serde_json::Value> {
        openchef_api::chef_tools()
    }

    fn call(
        &self,
        name: String,
        args: serde_json::Value,
        // Not raced: dropping the call mid-request could leave Chef's action done in
        // the daemon while Chef reads "cancelled" and tries again. Actions are short.
        _cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<(String, bool), RpcError>> {
        let (socket, token) = (self.socket.clone(), self.token.clone());
        Box::pin(async move {
            let c = Client::dial_with_token(&socket, MCP_CLIENT_NAME, token)
                .await
                .map_err(|e| RpcError::server(format!("reach the daemon: {e}")))?;
            let p = openchef_api::ChefActParams { tool: name, args };
            let acted = c.chef_act(&p).await;
            c.close();
            match acted {
                Ok(r) => Ok((r.text, r.refused)),
                Err(e) => Ok((format!("OpenChef refused: {e}"), true)),
            }
        })
    }
}
