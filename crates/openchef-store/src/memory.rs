//! Chef's memory (#334): lessons per project, found again with FTS5. How agents did and
//! what the user allows is not written anywhere anew: it is read from the attempts,
//! findings and requests of the last [`HISTORY_DAYS`] days.

use std::path::{Path, PathBuf};

use openchef_core::TaskId;
use openchef_core::memory::{clip_note, scrub_secrets};
use rusqlite::{Row, params};
use time::{Duration, OffsetDateTime};

use crate::sql::{folder_key, format_time, parse_enum, parse_time, path_text};
use crate::tasks::parse_files;
use crate::{Error, Store};

/// A task's lesson older than this is dropped: it tells how a project was half a year ago.
pub const LESSON_DAYS: i64 = 180;

/// The most lessons kept per project: notes of no task before those of tasks, then the
/// newest.
pub const LESSONS_PER_PROJECT: usize = 50;

/// How far back agents and the user's answers are looked at: models change.
pub const HISTORY_DAYS: i64 = 90;

/// The most words of a query that are searched for.
const MAX_QUERY_WORDS: usize = 32;

/// One lesson.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lesson {
    /// Store id.
    pub id: i64,
    /// The project's root, as the tasks there have it.
    pub repo_root: PathBuf,
    /// The task that taught it; `None` for a note about the project that was kept on
    /// purpose.
    pub task_id: Option<TaskId>,
    /// The lesson, without secrets and cut to a note's length.
    pub text: String,
    /// When it was written.
    pub created_at: OffsetDateTime,
}

/// An agent's finished attempt at a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedAttempt {
    /// The agent.
    pub agent: String,
    /// The CLI it ran on.
    pub runtime: String,
    /// The model it ran, when it named one: Chef or the user may have chosen another one
    /// than the agent's own.
    pub model: Option<String>,
    /// The step's title.
    pub title: String,
    /// The files the plan gave the step.
    pub files: Vec<String>,
    /// Its work passed the step's checks; else it failed or got stuck.
    pub verified: bool,
    /// Blocker and major findings that reviewers made and nobody dismissed.
    pub findings: u32,
}

/// A request the user answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAnswer {
    /// The tool.
    pub tool: String,
    /// The request in one line: for `Bash` the command.
    pub summary: String,
    /// The user allowed it.
    pub allowed: bool,
}

const COLUMNS: &str = "l.id, l.repo_root, l.task_id, l.text, l.created_at";

impl Store {
    /// Keeps a lesson about the project at `repo_root`, without its secrets, and drops
    /// the project's surplus ones: tasks' lessons first, then the oldest. A lesson of `task` takes the place of the one that
    /// task had, unless `keep` is set: then the earlier one stays.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] when nothing is left of the text or the root is not UTF-8;
    /// store failures.
    pub async fn add_lesson(
        &self,
        repo_root: &Path,
        task: Option<&TaskId>,
        text: &str,
        keep: bool,
    ) -> Result<(), Error> {
        let text = clip_note(&scrub_secrets(text));
        if text.is_empty() {
            return Err(Error::Invalid("the lesson is empty".to_owned()));
        }
        let root = path_text("repository root", repo_root)?;
        let task = task.map(|t| t.as_str().to_owned());
        let now = self.now();
        let old = format_time(now - Duration::days(LESSON_DAYS));
        let now = format_time(now);
        let most = i64::try_from(LESSONS_PER_PROJECT).unwrap_or(i64::MAX);
        let surplus = format!(
            "DELETE FROM lessons WHERE id IN (SELECT id FROM lessons WHERE {} = {} \
             ORDER BY task_id IS NOT NULL, created_at DESC, id DESC LIMIT -1 OFFSET ?2)",
            folder_key("repo_root"),
            folder_key("?1")
        );
        self.write(move |tx| {
            let had: i64 = tx.query_row(
                "SELECT COUNT(*) FROM lessons WHERE task_id = ?1",
                [&task],
                |r| r.get(0),
            )?;
            if keep && had > 0 {
                return Ok(());
            }
            let _replaced = tx.execute("DELETE FROM lessons WHERE task_id = ?1", [&task])?;
            let _added = tx.execute(
                "INSERT INTO lessons (repo_root, task_id, text, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![root, task, text, now],
            )?;
            let _stale = tx.execute(
                "DELETE FROM lessons WHERE created_at < ?1 AND task_id IS NOT NULL",
                [old],
            )?;
            let _surplus = tx.execute(&surplus, params![root, most])?;
            Ok(())
        })
        .await
    }

    /// The lessons of the project at `repo_root`, or of every project, newest first.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a root that is not UTF-8; store failures.
    pub async fn lessons(&self, repo_root: Option<&Path>) -> Result<Vec<Lesson>, Error> {
        let root = repo_root
            .map(|p| path_text("repository root", p))
            .transpose()?;
        let sql = format!(
            "SELECT {COLUMNS} FROM lessons l WHERE ?1 IS NULL OR {} = {} \
             ORDER BY l.created_at DESC, l.id DESC",
            folder_key("l.repo_root"),
            folder_key("?1")
        );
        self.read(move |c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map([root], |r| Ok(scan(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// What the project at `repo_root` knows about `text`: the lessons that share words
    /// with it, best match first, then its other notes of no task, newest first. Any text
    /// is a valid query.
    ///
    /// # Errors
    ///
    /// As [`Store::lessons`].
    pub async fn lessons_about(&self, repo_root: &Path, text: &str) -> Result<Vec<Lesson>, Error> {
        // An empty phrase matches nothing.
        let query = match_expression(text).unwrap_or_else(|| "\"\"".to_owned());
        let root = path_text("repository root", repo_root)?;
        let sql = format!(
            "WITH found AS MATERIALIZED (SELECT rowid AS id, bm25(lessons_fts) AS score \
              FROM lessons_fts WHERE lessons_fts MATCH ?1) \
             SELECT {COLUMNS} FROM lessons l LEFT JOIN found ON found.id = l.id \
             WHERE {} = {} AND (found.id IS NOT NULL OR l.task_id IS NULL) \
             ORDER BY found.id IS NULL, found.score, l.created_at DESC, l.id DESC",
            folder_key("l.repo_root"),
            folder_key("?2")
        );
        self.read(move |c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt.query_map(params![query, root], |r| Ok(scan(r)))?;
            rows.map(|r| r?).collect()
        })
        .await
    }

    /// Deletes one lesson; `false` when there is none with that id.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn forget_lesson(&self, id: i64) -> Result<bool, Error> {
        self.write(move |tx| Ok(tx.execute("DELETE FROM lessons WHERE id = ?1", [id])? == 1))
            .await
    }

    /// Deletes every lesson, and from now on looks at no attempt or answer from before.
    /// Returns how many lessons there were.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn forget_everything(&self) -> Result<usize, Error> {
        let now = format_time(self.now());
        self.write(move |tx| {
            let _set = tx.execute(
                "INSERT INTO memory_cutoff (id, at) VALUES (1, ?1) \
                 ON CONFLICT (id) DO UPDATE SET at = excluded.at",
                [now],
            )?;
            Ok(tx.execute("DELETE FROM lessons", [])?)
        })
        .await
    }

    /// The agents' finished attempts at steps. Only what tells something about the
    /// agent: not one that ran out of quota, that the account refused (no login, or a
    /// plan without the model), was stopped, or whose CLI never opened a session.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn finished_attempts(&self) -> Result<Vec<FinishedAttempt>, Error> {
        let since = self.history_start();
        self.read(move |c| {
            // A finding belongs to the attempt that was under review: the step's last
            // one from before the reviewer's.
            let mut stmt = c.prepare(
                "SELECT a.agent, a.runtime, nullif(a.model, ''), s.title, s.files, \
                 a.status = 'succeeded', \
                 (SELECT COUNT(*) FROM findings f WHERE f.task_id = a.task_id \
                  AND f.step_idx = a.step_idx AND f.phase = 'review' \
                  AND f.severity IN ('blocker', 'major') AND f.status <> 'dismissed' \
                  AND a.id = (SELECT MAX(i.id) FROM attempts i WHERE i.task_id = a.task_id \
                   AND i.step_idx = a.step_idx AND i.role = 'implement' AND i.id < f.attempt_id)) \
                 FROM attempts a JOIN steps s ON s.task_id = a.task_id AND s.idx = a.step_idx \
                 WHERE a.role = 'implement' AND a.status IN ('succeeded', 'failed') \
                 AND a.ended_at > max(?1, coalesce((SELECT at FROM memory_cutoff), '')) \
                 AND EXISTS (SELECT 1 FROM sessions n WHERE n.attempt_id = a.id \
                  AND n.native_id IS NOT NULL) \
                 AND (a.status = 'succeeded' OR NOT EXISTS (SELECT 1 FROM turns t \
                  JOIN sessions n ON n.id = t.session_id WHERE n.attempt_id = a.id \
                  AND t.outcome IN ('auth', 'not_in_plan'))) ORDER BY a.id",
            )?;
            let rows = stmt.query_map([since], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, String>(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?;
            rows.map(|r| {
                let (agent, runtime, model, title, files, verified, findings) = r?;
                Ok(FinishedAttempt {
                    agent,
                    runtime,
                    model,
                    title,
                    files: parse_files(&files)?,
                    verified,
                    findings,
                })
            })
            .collect()
        })
        .await
    }

    /// The requests the user answered themselves with yes or no.
    ///
    /// # Errors
    ///
    /// Store failures.
    pub async fn user_answers(&self) -> Result<Vec<UserAnswer>, Error> {
        let since = self.history_start();
        self.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT tool, summary, status = 'allowed' FROM approvals \
                 WHERE decided_by = 'user' AND status IN ('allowed', 'denied', 'rejected') \
                 AND kind <> 'question' AND tool IS NOT NULL \
                 AND decided_at > max(?1, coalesce((SELECT at FROM memory_cutoff), '')) \
                 ORDER BY id",
            )?;
            let rows = stmt.query_map([since], |r| {
                Ok(UserAnswer {
                    tool: r.get(0)?,
                    summary: r.get(1)?,
                    allowed: r.get(2)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .await
    }

    fn history_start(&self) -> String {
        format_time(self.now() - Duration::days(HISTORY_DAYS))
    }
}

/// The FTS5 expression for free text: its words, quoted and joined with `OR`. `None` when
/// it has none of two characters or more.
fn match_expression(text: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        // Only letters and digits, so it needs no escaping inside the quotes.
        let quoted = format!("\"{}\"", word.to_lowercase());
        if word.chars().count() > 1 && !words.contains(&quoted) {
            words.push(quoted);
        }
        if words.len() == MAX_QUERY_WORDS {
            break;
        }
    }
    (!words.is_empty()).then(|| words.join(" OR "))
}

fn scan(r: &Row<'_>) -> Result<Lesson, Error> {
    let task: Option<String> = r.get(2)?;
    Ok(Lesson {
        id: r.get(0)?,
        repo_root: PathBuf::from(r.get::<_, String>(1)?),
        task_id: task
            .map(|t| parse_enum("lessons.task_id", &t))
            .transpose()?,
        text: r.get(3)?,
        created_at: parse_time("lessons.created_at", &r.get::<_, String>(4)?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::match_expression;

    #[test]
    fn any_text_is_a_valid_query() {
        assert_eq!(match_expression(""), None);
        assert_eq!(match_expression("a \" * ^ ( )"), None);
        assert_eq!(
            match_expression("NEAR(foo-bar) key:value Foo"),
            Some(r#""near" OR "foo" OR "bar" OR "key" OR "value""#.to_owned())
        );
        let many: Vec<String> = (10..99).map(|i| format!("w{i}")).collect();
        let words = match_expression(&many.join(" ")).unwrap();
        assert_eq!(words.matches(" OR ").count(), 31);
    }
}
