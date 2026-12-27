//! `openchef memory [list|forget|on|off]` (#334): what Chef learned, and its switch.

use std::io::Write;

use openchef_api::{Client, LessonWire, MemoryWire, friendly};
use openchef_config::Paths;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::cli::{MemoryArgs, MemoryCommand};
use crate::commands::daemon::{CLIENT_NAME, client_runtime, report};
use crate::exit;
use crate::output::table;
use crate::render::since;

pub(crate) fn run(out: &mut dyn Write, paths: &Paths, args: &MemoryArgs) -> anyhow::Result<i32> {
    client_runtime()?.block_on(async {
        let c = Client::dial(&paths.socket, CLIENT_NAME).await?;
        let done = answer(out, &c, args).await;
        c.close();
        done?;
        Ok(exit::OK)
    })
}

async fn answer(out: &mut dyn Write, c: &Client, args: &MemoryArgs) -> anyhow::Result<()> {
    let failed = |e: openchef_api::Error| anyhow::anyhow!(friendly(&e));
    let set = async |enabled: bool| c.memory_set(enabled).await.map_err(failed);
    match &args.command {
        None | Some(MemoryCommand::List) => {
            let m = c.memory_list().await.map_err(failed)?;
            report(out, args.json, &m, &shown(&m, OffsetDateTime::now_utc()))
        }
        Some(MemoryCommand::On) => {
            let r = set(true).await?;
            report(out, args.json, &r, "Chef's memory is on.")
        }
        Some(MemoryCommand::Off) => {
            let r = set(false).await?;
            let text = "Chef's memory is off. What it holds stays until you forget it.";
            report(out, args.json, &r, text)
        }
        Some(MemoryCommand::Forget(f)) => {
            let (r, text) = match (f.id, f.all) {
                (Some(id), _) => {
                    let r = c.memory_forget(id).await.map_err(failed)?;
                    anyhow::ensure!(r.lessons > 0, "there is no lesson {id}");
                    (r, format!("Lesson {id} is forgotten."))
                }
                (None, true) => {
                    let r = c.memory_forget_all().await.map_err(failed)?;
                    let text = "Everything is forgotten: the lessons, how the agents did and what you answered.";
                    (r, text.to_owned())
                }
                (None, false) => anyhow::bail!("name a lesson or pass --all"),
            };
            report(out, args.json, &r, &text)
        }
    }
}

fn shown(m: &MemoryWire, now: OffsetDateTime) -> String {
    let state = if m.enabled { "on" } else { "off" };
    let mut parts = vec![format!("Chef's memory is {state}.")];
    if m.lessons.is_empty() {
        parts.push("Lessons\n  None yet. A finished task leaves one.".to_owned());
    } else {
        let lessons: Vec<String> = m.lessons.iter().map(|l| lesson(l, now)).collect();
        parts.push(format!("Lessons\n{}", lessons.join("\n")));
    }
    if !m.agents.is_empty() {
        let mut rows = vec![cells(["AGENT", "WORK", "PASSED", "SERIOUS FINDINGS"])];
        rows.extend(m.agents.iter().map(|t| {
            let passed = format!("{} of {}", t.verified, t.attempts);
            cells([&t.agent, &t.work, &passed, &t.findings.to_string()])
        }));
        parts.push(format!(
            "How the agents did (last 90 days)\n{}",
            table(&rows).trim_end()
        ));
    }
    if !m.answers.is_empty() {
        let mut rows = vec![cells(["REQUEST", "ALLOWED", "REFUSED"])];
        rows.extend(
            m.answers
                .iter()
                .map(|a| cells([&a.what, &a.allowed.to_string(), &a.denied.to_string()])),
        );
        parts.push(format!(
            "What you answered (last 90 days)\n{}",
            table(&rows).trim_end()
        ));
    }
    parts.join("\n\n")
}

fn cells<const N: usize>(row: [&str; N]) -> Vec<String> {
    row.map(str::to_owned).to_vec()
}

fn lesson(l: &LessonWire, now: OffsetDateTime) -> String {
    let when = OffsetDateTime::parse(&l.created_at, &Rfc3339)
        .map_or_else(|_| "-".to_owned(), |at| since(at, now));
    let text = l.text.replace('\n', "\n      ");
    format!("  {:<3} {}  {when}\n      {text}", l.id, l.project)
}

#[cfg(test)]
mod tests {
    use openchef_api::{AnswerWire, TrackWire};

    use super::*;

    #[test]
    fn everything_it_holds_is_shown() {
        let m = MemoryWire {
            enabled: true,
            lessons: vec![LessonWire {
                id: 7,
                project: "/repo".into(),
                task: None,
                text: "Add the parser: done.\nChecks that passed: `make check`.".into(),
                created_at: "2026-12-27T10:00:00Z".into(),
            }],
            agents: vec![TrackWire {
                agent: "opus".into(),
                work: "feature".into(),
                attempts: 10,
                verified: 8,
                findings: 3,
            }],
            answers: vec![AnswerWire {
                what: "Bash(npm test:*)".into(),
                allowed: 4,
                denied: 0,
            }],
        };
        assert_eq!(
            shown(&m, time::macros::datetime!(2026-12-27 13:30 UTC)),
            "Chef's memory is on.\n\n\
             Lessons\n  7   /repo  3h ago\n      Add the parser: done.\n      \
             Checks that passed: `make check`.\n\n\
             How the agents did (last 90 days)\n\
             AGENT  WORK     PASSED   SERIOUS FINDINGS\n\
             opus   feature  8 of 10  3\n\n\
             What you answered (last 90 days)\n\
             REQUEST           ALLOWED  REFUSED\n\
             Bash(npm test:*)  4        0"
        );
    }

    #[test]
    fn an_empty_memory_says_where_lessons_come_from() {
        assert_eq!(
            shown(&MemoryWire::default(), OffsetDateTime::UNIX_EPOCH),
            "Chef's memory is off.\n\nLessons\n  None yet. A finished task leaves one."
        );
    }
}
