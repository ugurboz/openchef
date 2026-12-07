//! `openchef report <task>` (§21.4): what a task did, as plain sections or as JSON.

use std::io::Write;

use anyhow::Context as _;
use openchef_api::{Client, Report, friendly};
use openchef_config::Paths;

use crate::cli::ReportArgs;
use crate::commands::daemon::{CLIENT_NAME, client_runtime};
use crate::exit;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &ReportArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = Client::dial(&paths.socket, CLIENT_NAME).await?;
        let result = c.report(&args.task).await;
        c.close();
        let r = result.map_err(|e| anyhow::anyhow!(friendly(&e)))?;
        write(out, &r, args.json)?;
        Ok(exit::OK)
    })
}

/// The report as pretty JSON (the `task/report` result) or as its sections.
fn write(out: &mut dyn Write, r: &Report, json: bool) -> anyhow::Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, r).context("encode the report")?;
        writeln!(out)?;
    } else {
        for line in r.lines() {
            writeln!(out, "{line}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use openchef_api::{REPORT_SCHEMA, Report};

    /// A report with every section (the API's fixture).
    fn full() -> Report {
        serde_json::from_str(include_str!(
            "../../../openchef-api/tests/fixtures/report.json"
        ))
        .unwrap()
    }

    fn printed(r: &Report, json: bool) -> String {
        let mut out = Vec::new();
        super::write(&mut out, r, json).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn report_text() {
        insta::assert_snapshot!(printed(&full(), false));
    }

    #[test]
    fn report_json_keeps_to_the_schema() {
        let raw = serde_json::from_str(REPORT_SCHEMA).unwrap();
        let schema = openchef_runtime::schema::Schema::compile(&raw).unwrap();
        let json: serde_json::Value = serde_json::from_str(&printed(&full(), true)).unwrap();
        schema.validate(&json).unwrap();
    }
}
