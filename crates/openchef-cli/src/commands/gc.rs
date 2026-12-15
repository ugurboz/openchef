//! `openchef gc [--dry-run]` (#252): removes what finished tasks left behind.

use std::io::Write;

use openchef_api::{GcParams, GcResult, friendly};
use openchef_config::Paths;

use crate::cli::GcArgs;
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &GcArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = openchef_api::Client::dial(&paths.socket, CLIENT_NAME).await?;
        let result = c
            .gc(GcParams {
                dry_run: args.dry_run,
            })
            .await;
        c.close();
        let r = result.map_err(|e| anyhow::anyhow!(friendly(&e)))?;
        report(out, args.json, &r, &shown(&r))?;
        Ok(exit::OK)
    })
}

/// The result for people.
pub(crate) fn shown(r: &GcResult) -> String {
    if r.days == 0 {
        return "retention is off ([retention] days = 0): nothing is removed".to_owned();
    }
    let verb = if r.dry_run { "would remove" } else { "removed" };
    let mut lines = vec![format!(
        "{} finished tasks older than {} days",
        r.tasks.len(),
        r.days
    )];
    lines.extend(r.removed.iter().map(|p| format!("{verb} {p}")));
    let rows: Vec<String> = r
        .rows
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(table, n)| format!("{table} {n}"))
        .collect();
    if !rows.is_empty() {
        lines.push(format!("{verb} rows: {}", rows.join(", ")));
    }
    lines.extend(
        r.kept
            .iter()
            .map(|k| format!("kept ({}): {}", k.task, k.why)),
    );
    if r.removed.is_empty() && rows.is_empty() && r.kept.is_empty() {
        lines.push("nothing to remove".to_owned());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use openchef_api::{GcKept, GcResult};

    #[test]
    fn shown_tells_what_went_and_what_stayed() {
        let r = GcResult {
            days: 30,
            dry_run: true,
            tasks: vec!["a".into(), "b".into()],
            removed: vec!["/w/a".into()],
            kept: vec![GcKept {
                task: "b".into(),
                why: "its work is not merged".into(),
            }],
            rows: [("turns".to_owned(), 3), ("spend".to_owned(), 0)].into(),
        };
        let text = super::shown(&r);
        assert!(
            text.contains("2 finished tasks older than 30 days"),
            "{text}"
        );
        assert!(text.contains("would remove /w/a"), "{text}");
        assert!(text.contains("would remove rows: turns 3"), "{text}");
        assert!(!text.contains("spend"), "{text}");
        assert!(text.contains("kept (b): its work is not merged"), "{text}");
        let off = super::shown(&GcResult::default());
        assert!(off.contains("retention is off"), "{off}");
    }
}
