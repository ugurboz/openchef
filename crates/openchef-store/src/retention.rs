//! Pruning what finished tasks leave behind (#252): the rows that only grow.

use rusqlite::params;
use time::OffsetDateTime;

use crate::sql::{format_time, terminal_sql};
use crate::tasks::{TASK_COLUMNS, scan_task};
use crate::{Error, Store};

/// How many rows each prune removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pruned {
    /// Turns of the pruned tasks' sessions.
    pub turns: u64,
    /// Chef's actions on the pruned tasks.
    pub chef_actions: u64,
    /// Chat messages older than the window.
    pub messages: u64,
    /// Step costs older than the window, past each pool's newest `keep_costs`.
    pub usage: u64,
    /// API spend older than the window.
    pub spend: u64,
    /// Chef's own moves older than the window.
    pub chef_moves: u64,
}

impl Store {
    /// Done, failed and cancelled tasks that last changed before `before`, oldest first.
    ///
    /// # Errors
    ///
    /// When the database fails or holds a malformed row.
    pub async fn finished_before(
        &self,
        before: OffsetDateTime,
    ) -> Result<Vec<openchef_core::Task>, Error> {
        let sql = format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE status IN {} AND updated_at < ?1 \
             ORDER BY updated_at, id",
            terminal_sql()
        );
        let before = format_time(before);
        self.read(move |c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![before], |r| Ok(scan_task(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// Removes the turns and Chef's actions of `tasks`, and the chat messages, step
    /// costs, spend and Chef's moves from before `before`; each pool keeps its newest
    /// `keep_costs` step costs, which admission estimates read. Task, step, attempt and
    /// session rows stay. With `dry_run` it only counts.
    ///
    /// # Errors
    ///
    /// When the database fails.
    pub async fn prune(
        &self,
        tasks: Vec<openchef_core::TaskId>,
        before: OffsetDateTime,
        keep_costs: u32,
        dry_run: bool,
    ) -> Result<Pruned, Error> {
        let before = format_time(before);
        self.write(move |tx| {
            let mut out = Pruned::default();
            for id in &tasks {
                out.turns += run(
                    tx,
                    dry_run,
                    "turns WHERE session_id IN (SELECT s.id FROM sessions s \
                     JOIN attempts a ON s.attempt_id = a.id WHERE a.task_id = ?1)",
                    params![id.as_str()],
                )?;
                out.chef_actions += run(
                    tx,
                    dry_run,
                    "chef_actions WHERE task_id = ?1",
                    params![id.as_str()],
                )?;
            }
            out.messages = run(tx, dry_run, "messages WHERE at < ?1", params![before])?;
            out.usage = run(
                tx,
                dry_run,
                "usage WHERE at < ?1 AND id NOT IN (SELECT id FROM (SELECT id, \
                 ROW_NUMBER() OVER (PARTITION BY pool ORDER BY id DESC) AS r FROM usage) \
                 WHERE r <= ?2)",
                params![before, keep_costs],
            )?;
            out.spend = run(tx, dry_run, "spend WHERE at < ?1", params![before])?;
            out.chef_moves = run(tx, dry_run, "chef_moves WHERE at < ?1", params![before])?;
            Ok(out)
        })
        .await
    }
}

/// Deletes the rows `from_where` names (`<table> WHERE …`), or only counts them.
fn run(
    tx: &rusqlite::Transaction<'_>,
    dry_run: bool,
    from_where: &str,
    p: impl rusqlite::Params,
) -> Result<u64, Error> {
    if dry_run {
        let n: i64 = tx.query_row(&format!("SELECT COUNT(*) FROM {from_where}"), p, |r| {
            r.get(0)
        })?;
        return Ok(u64::try_from(n).unwrap_or(0));
    }
    let n = tx.execute(&format!("DELETE FROM {from_where}"), p)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
