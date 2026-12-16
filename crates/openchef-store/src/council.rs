//! The plans of a council task (D-101): every member's plan, its Borda score, which one
//! was chosen, and the member's ranking and critique of all of them.

use openchef_core::TaskId;
use rusqlite::params;

use crate::sql::{format_time, non_empty};
use crate::{Error, Store};

/// One member's plan in a council.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CouncilPlan {
    /// The task.
    pub task_id: TaskId,
    /// The plan's letter in the debate (`A`, `B`, …).
    pub label: String,
    /// The member's attempt.
    pub attempt_id: i64,
    /// The member's agent, runtime and model.
    pub agent: String,
    /// The member's runtime.
    pub runtime: String,
    /// The member's model; empty for the runtime's default.
    pub model: String,
    /// The plan, as the plan schema's JSON.
    pub plan: String,
    /// Its Borda score from the members' rankings.
    pub score: u32,
    /// Whether it became the task's plan.
    pub chosen: bool,
    /// The member's ranking of every plan, best first (letters, comma-separated);
    /// `None` when it gave none.
    pub ranking: Option<String>,
    /// The member's critique of the others' plans.
    pub critique: Option<String>,
}

impl Store {
    /// Records a council's plans, replacing any of an earlier council of the task.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] without plans or with plans of another task.
    pub async fn record_council(
        &self,
        task: &TaskId,
        plans: Vec<CouncilPlan>,
    ) -> Result<(), Error> {
        if plans.is_empty() || plans.iter().any(|p| p.task_id != *task) {
            return Err(Error::Invalid(format!(
                "council of task {task}: no plans of it"
            )));
        }
        let (task, now) = (task.clone(), format_time(self.now()));
        self.write(move |tx| {
            let _ = tx.execute("DELETE FROM council_plans WHERE task_id = ?1", [task.as_str()])?;
            for p in &plans {
                let _ = tx.execute(
                    "INSERT INTO council_plans (task_id, label, attempt_id, agent, runtime, model, plan, \
                     score, chosen, ranking, critique, created_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    params![
                        p.task_id.as_str(), p.label, p.attempt_id, p.agent, p.runtime, p.model, p.plan,
                        p.score, i64::from(p.chosen), p.ranking.as_deref().and_then(non_empty),
                        p.critique.as_deref().and_then(non_empty), now
                    ],
                )?;
            }
            Ok(())
        })
        .await
    }

    /// A council's plans in letter order; empty when the task had no council.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn council(&self, task: &TaskId) -> Result<Vec<CouncilPlan>, Error> {
        let task = task.clone();
        self.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT label, attempt_id, agent, runtime, model, plan, score, chosen, ranking, critique \
                 FROM council_plans WHERE task_id = ?1 ORDER BY label",
            )?;
            let rows = stmt.query_map([task.as_str()], |r| {
                Ok(CouncilPlan {
                    task_id: task.clone(),
                    label: r.get(0)?,
                    attempt_id: r.get(1)?,
                    agent: r.get(2)?,
                    runtime: r.get(3)?,
                    model: r.get(4)?,
                    plan: r.get(5)?,
                    score: r.get(6)?,
                    chosen: r.get::<_, i64>(7)? != 0,
                    ranking: r.get(8)?,
                    critique: r.get(9)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }
}
