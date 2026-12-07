//! What Chef did to each task and why (D-046, R7.C4), and how Chef moved between
//! agents (D-062, D-063, #167).

use openchef_core::{ChefMoveKind, TaskId};
use rusqlite::params;
use time::OffsetDateTime;

use crate::sql::{format_time, parse_enum, parse_time};
use crate::{Error, Store};

/// One of Chef's actions on a task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChefActionRow {
    /// When.
    pub at: OffsetDateTime,
    /// Chef's agent.
    pub agent: String,
    /// The tool.
    pub tool: String,
    /// Its target and reason.
    pub message: String,
}

impl Store {
    /// Records one of Chef's actions on `task`.
    ///
    /// # Errors
    ///
    /// Store failures, an unknown task.
    pub async fn record_chef_action(&self, task: &TaskId, row: ChefActionRow) -> Result<(), Error> {
        let task = task.clone();
        self.write(move |tx| {
            let _ = tx.execute(
                "INSERT INTO chef_actions (task_id, at, agent, tool, message) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![task.as_str(), format_time(row.at), row.agent, row.tool, row.message],
            )?;
            Ok(())
        })
        .await
    }

    /// Chef's actions on `task`, oldest first.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn chef_actions(&self, task: &TaskId) -> Result<Vec<ChefActionRow>, Error> {
        let task = task.clone();
        self.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT at, agent, tool, message FROM chef_actions WHERE task_id = ?1 ORDER BY id",
            )?;
            let rows = stmt.query_map([task.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (at, agent, tool, message) = row?;
                out.push(ChefActionRow {
                    at: parse_time("chef_actions.at", &at)?,
                    agent,
                    tool,
                    message,
                });
            }
            Ok(out)
        })
        .await
    }
}

/// One of Chef's moves between agents (D-062, D-063).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChefMove {
    /// When.
    pub at: OffsetDateTime,
    /// What kind of move.
    pub kind: ChefMoveKind,
    /// The agent Chef left, as `name (model, effort)`.
    pub from: String,
    /// The agent Chef moved to, as `name (model, effort)`.
    pub to: String,
    /// Why.
    pub why: String,
}

impl Store {
    /// Records one of Chef's moves.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn record_chef_move(&self, m: ChefMove) -> Result<(), Error> {
        self.write(move |tx| {
            let _ = tx.execute(
                "INSERT INTO chef_moves (at, kind, from_agent, to_agent, why) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![format_time(m.at), m.kind.as_str(), m.from, m.to, m.why],
            )?;
            Ok(())
        })
        .await
    }

    /// Chef's moves from `since` up to `until` (to now when `None`), oldest first.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn chef_moves(
        &self,
        since: OffsetDateTime,
        until: Option<OffsetDateTime>,
    ) -> Result<Vec<ChefMove>, Error> {
        let (since, until) = (format_time(since), until.map(format_time));
        self.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT at, kind, from_agent, to_agent, why FROM chef_moves \
                 WHERE at >= ?1 AND (?2 IS NULL OR at <= ?2) ORDER BY at, id",
            )?;
            let rows = stmt.query_map(params![since, until], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (at, kind, from, to, why) = row?;
                out.push(ChefMove {
                    at: parse_time("chef_moves.at", &at)?,
                    kind: parse_enum("chef_moves.kind", &kind)?,
                    from,
                    to,
                    why,
                });
            }
            Ok(out)
        })
        .await
    }
}
