//! Preparing the sandbox before an agent starts in it (#717).

use std::io::Read as _;
use std::time::Duration;

use openchef_core::{Attempt, Task};
use openchef_procs::{Exit, Process};
use tokio_util::sync::CancellationToken;

use crate::engine::{Error, Run};
use crate::router::Agent;

/// A preparation that takes longer than this is shown: most end at once.
const QUIET: Duration = Duration::from_secs(2);

fn failed(why: impl std::fmt::Display) -> Error {
    Error::Session(format!("prepare the sandbox: {why}"))
}

impl Run<'_> {
    /// Runs what the sandbox needs before `agent` can start in it, until it ends or the
    /// task is stopped. It has no time limit of its own: how long it takes depends on
    /// how many files the task may use.
    pub(crate) async fn prepare_sandbox(
        &self,
        task: &Task,
        agent: &Agent,
        a: &Attempt,
    ) -> Result<(), Error> {
        let Some(prepare) = &self.e.cfg.prepare_sandbox else {
            return Ok(());
        };
        let Some(spec) = prepare(task, agent).map_err(failed)? else {
            return Ok(());
        };
        let mut process = tokio::task::spawn_blocking(move || Process::start(spec))
            .await
            .map_err(failed)?
            .map_err(failed)?;
        process.stdin().close();
        let ended = async {
            tokio::select! {
                exit = process.wait() => return exit,
                () = tokio::time::sleep(QUIET) => {}
            }
            self.notice(
                a.step_index,
                Some(a.id),
                format!(
                    "preparing the sandbox for {}: a large project takes a while the first time",
                    agent.name
                ),
            );
            process.wait().await
        };
        let exit = tokio::select! {
            exit = ended => exit,
            () = self.shutdown.cancelled() => {
                // Nothing to wait for: a cut preparation is done again.
                let now = CancellationToken::new();
                now.cancel();
                process.terminate(Duration::ZERO, &now).await.map_err(failed)?;
                return Err(Error::Shutdown);
            }
        };
        if exit.success() {
            return Ok(());
        }
        let mut said = String::new();
        if let Some(mut pipe) = process.take_stderr() {
            // The process is gone, so this ends; without its words the exit still tells.
            let _read = pipe.read_to_string(&mut said);
        }
        let how = match exit {
            Exit::Status(status) => status.to_string(),
            Exit::WaitFailed(why) => why,
        };
        Err(failed(format!("{how}: {}", said.trim())))
    }
}
