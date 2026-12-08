//! `task/report` (§21.4): what a task did, for the user coming back. The result is the
//! engine's [`Report`], sent as it is (its JSON Schema is `schema/report.schema.json`).

pub use openchef_engine::service::{
    Assumptions, AwayQuestion, DeferredItem, DeferredState, Failover, FinalAnswer, FindingLine,
    Granted, Merge, QuotaWait, Report, StepAnswer, StepLine, Verification,
};

use crate::{Client, Error, TaskParams};

/// A task's report; params [`TaskParams`], result [`Report`].
pub const METHOD_TASK_REPORT: &str = "task/report";

/// The JSON Schema every `task/report` result satisfies.
pub const REPORT_SCHEMA: &str = include_str!("../schema/report.schema.json");

impl Client {
    /// A task's report.
    ///
    /// # Errors
    ///
    /// When the call fails.
    pub async fn report(&self, id: &str) -> Result<Report, Error> {
        self.call(METHOD_TASK_REPORT, TaskParams { id: id.to_owned() })
            .await
    }
}
