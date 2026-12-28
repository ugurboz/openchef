//! Chef's memory (#334): lessons, and what the store's history says about agents and the
//! user's answers.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::wildcard_enum_match_arm
)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use openchef_core::TaskId;
use openchef_store::{HISTORY_DAYS, LESSON_DAYS, LESSONS_PER_PROJECT, OpenOptions, Store};
use time::macros::datetime;
use time::{Duration, OffsetDateTime};

const HERE: &str = "/repo";
const THERE: &str = "/other";
const START: OffsetDateTime = datetime!(2026-12-01 10:00 UTC);

/// A store whose clock the test sets, with the tasks `aaaaaaaaaa` and `bbbbbbbbbb`.
struct Fixture {
    dir: tempfile::TempDir,
    store: Store,
    now: Arc<Mutex<OffsetDateTime>>,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(Mutex::new(START));
        let clock = Arc::clone(&now);
        let store = Store::open_with(
            &dir.path().join("state.db"),
            OpenOptions {
                clock: Some(Arc::new(move || *clock.lock().unwrap())),
                ..OpenOptions::default()
            },
        )
        .await
        .unwrap();
        let f = Self { dir, store, now };
        for id in ["aaaaaaaaaa", "bbbbbbbbbb"] {
            f.task(id);
        }
        f
    }

    fn sql(&self, sql: &str) {
        rusqlite::Connection::open(self.dir.path().join("state.db"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    }

    fn later(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }

    async fn learn(&self, root: &str, text: &str) {
        self.store
            .add_lesson(Path::new(root), None, text, false)
            .await
            .unwrap();
    }

    /// A lesson that a new finished task left.
    async fn taught(&self, id: &str, text: &str) {
        self.task(id);
        self.store
            .add_lesson(Path::new(HERE), Some(&task(id)), text, true)
            .await
            .unwrap();
    }

    fn task(&self, id: &str) {
        self.sql(&format!(
            "INSERT OR IGNORE INTO tasks (id, kind, status, prompt, repo_root, mode, backend,
                                          importance, permission_mode, created_at, updated_at)
             VALUES ('{id}', 'pipeline', 'running', 'p', '{HERE}', 'isolated', 'local',
                     'normal', 'manual', '{T}', '{T}')"
        ));
    }

    async fn texts(&self, root: Option<&str>) -> Vec<String> {
        let found = self.store.lessons(root.map(Path::new)).await.unwrap();
        found.into_iter().map(|l| l.text).collect()
    }

    async fn about(&self, text: &str) -> Vec<String> {
        let found = self.store.lessons_about(Path::new(HERE), text).await;
        found.unwrap().into_iter().map(|l| l.text).collect()
    }

    /// An implement attempt at `step`, with a session unless its CLI never opened one.
    fn attempt(&self, id: u32, step: u32, agent: &str, status: &str, opened: bool) {
        self.sql(&format!(
            "INSERT INTO attempts (id, task_id, step_idx, role, agent, runtime, pool, status,
                                   started_at, ended_at)
             VALUES ({id}, 'aaaaaaaaaa', {step}, 'implement', '{agent}', 'claude', 'max',
                     '{status}', '{T}', '{T}')"
        ));
        if opened {
            self.sql(&format!(
                "INSERT INTO sessions (attempt_id, runtime, native_id, pid, start_token, state,
                                       opened_at)
                 VALUES ({id}, 'claude', 'n{id}', 1, '1', 'closed', '{T}')"
            ));
        }
    }

    fn step(&self, idx: u32, title: &str) {
        self.sql(&format!(
            "INSERT INTO steps (task_id, idx, title, prompt, files, importance, status, updated_at)
             VALUES ('aaaaaaaaaa', {idx}, '{title}', 'p', '[\"src/a.rs\"]', 'normal', 'running',
                     '{T}')"
        ));
    }
}

/// A day after [`START`], when what the tests insert by hand happened.
const T: &str = "2026-12-02T10:00:00.000000000Z";

fn task(id: &str) -> TaskId {
    id.parse().unwrap()
}

#[tokio::test]
async fn lessons_belong_to_their_project_and_keep_no_secret() {
    let f = Fixture::new().await;
    f.learn(HERE, "run nextest, not cargo test").await;
    f.later(Duration::minutes(1));
    f.learn(HERE, "deploy with TOKEN=hunter2 set").await;
    f.learn(THERE, "nextest is not installed").await;

    assert_eq!(
        f.texts(Some(HERE)).await,
        [
            "deploy with TOKEN=[redacted] set",
            "run nextest, not cargo test"
        ]
    );
    assert_eq!(f.texts(None).await.len(), 3);
    let empty = f.store.add_lesson(Path::new(HERE), None, " \n ", false);
    assert!(empty.await.is_err());
}

/// Whatever a request says is searched for as words.
#[tokio::test]
async fn any_request_finds_lessons_or_nothing() {
    let f = Fixture::new().await;
    f.taught("aaaaaaaaaa", "the parser needs nextest").await;
    f.taught("bbbbbbbbbb", "the server needs a port").await;
    for text in ["", "\"", "NEAR(", "a* OR", "x' --", "col:val ^", "日本"] {
        assert_eq!(f.about(text).await, Vec::<String>::new(), "{text:?}");
    }
    assert_eq!(
        f.about("\"PARSER\" AND (").await,
        ["the parser needs nextest"]
    );
}

/// What Chef keeps about the project itself is for every goal: "the tests need Node 22"
/// shares no word with "add a button". It comes after what is about the goal.
#[tokio::test]
async fn a_note_of_no_task_is_about_every_goal() {
    let f = Fixture::new().await;
    f.learn(HERE, "the tests run with make").await;
    f.learn(THERE, "elsewhere").await;
    f.taught("aaaaaaaaaa", "the parser failed first").await;
    assert_eq!(f.about("add a button").await, ["the tests run with make"]);
    assert_eq!(
        f.about("add a parser").await,
        ["the parser failed first", "the tests run with make"]
    );
    assert_eq!(f.about("").await, ["the tests run with make"]);
}

/// A task has one lesson: Chef's own takes the place of the one OpenChef wrote, which
/// never takes the place of Chef's.
#[tokio::test]
async fn a_task_keeps_one_lesson() {
    let f = Fixture::new().await;
    let (a, b) = (task("aaaaaaaaaa"), task("bbbbbbbbbb"));
    let add = async |id: &TaskId, text: &str, keep: bool| {
        let added = f.store.add_lesson(Path::new(HERE), Some(id), text, keep);
        added.await.unwrap();
    };
    add(&a, "written by OpenChef", true).await;
    add(&a, "written by Chef", false).await;
    add(&a, "written by OpenChef again", true).await;
    add(&b, "of another task", true).await;
    assert_eq!(
        f.texts(Some(HERE)).await,
        ["of another task", "written by Chef"]
    );
    assert_eq!(f.store.lessons(None).await.unwrap()[1].task_id, Some(a));
}

/// Finished tasks push out what older ones left, never a note that was kept on purpose.
#[tokio::test]
async fn old_and_surplus_lessons_go() {
    let f = Fixture::new().await;
    f.learn(HERE, "kept on purpose").await;
    f.taught("aaaaaaaaaa", "from long ago").await;
    f.later(Duration::days(LESSON_DAYS + 1));
    for i in 0..LESSONS_PER_PROJECT {
        f.taught(&format!("task{i:0>6}"), &format!("number {i}"))
            .await;
        f.later(Duration::seconds(1));
    }
    let left = f.texts(None).await;
    assert_eq!(left.len(), LESSONS_PER_PROJECT);
    assert!(!left.contains(&"number 0".to_owned()), "the oldest went");
    assert!(!left.contains(&"from long ago".to_owned()));
    assert_eq!(f.about("0").await, ["kept on purpose"], "also the index");

    for i in 0..LESSONS_PER_PROJECT {
        f.learn(HERE, &format!("note {i}")).await;
        f.later(Duration::seconds(1));
    }
    let left = f.texts(None).await;
    assert_eq!(left.len(), LESSONS_PER_PROJECT);
    assert!(left.iter().all(|l| l.starts_with("note ")), "{left:?}");
}

/// #334: running out of quota, an account without the model or a login, a stopped daemon
/// and a CLI that never opened say nothing about the agent. A finding counts for the attempt it was made on, unless dismissed.
#[tokio::test]
async fn attempts_tell_what_an_agent_did() {
    let f = Fixture::new().await;
    f.step(1, "Add the parser");
    f.step(2, "Fix the lexer");
    f.attempt(1, 1, "gpt", "failed", true);
    f.attempt(2, 1, "opus", "succeeded", true);
    f.attempt(3, 2, "gemini", "failed_over", true);
    f.attempt(4, 2, "gemini", "interrupted", true);
    f.attempt(5, 2, "gemini", "failed", false);
    // The account refused these, whatever the agent can do; attempt 1 was the agent's own.
    f.attempt(7, 2, "qwen", "failed", true);
    f.attempt(8, 2, "grok", "failed", true);
    for (attempt, outcome) in [(1, "unknown"), (7, "not_in_plan"), (8, "auth")] {
        f.sql(&format!(
            "INSERT INTO turns (session_id, seq, kind, message, status, outcome, started_at, ended_at)
             SELECT id, 1, 'prompt', 'do it', 'failed', '{outcome}', '{T}', '{T}'
             FROM sessions WHERE attempt_id = {attempt}"
        ));
    }
    f.sql(&format!(
        "INSERT INTO attempts (id, task_id, step_idx, role, agent, runtime, pool, status,
                               started_at, ended_at)
         VALUES (6, 'aaaaaaaaaa', 1, 'review', 'sonnet', 'claude', 'max', 'succeeded', '{T}', '{T}')"
    ));
    for (n, severity, status) in [
        (1, "blocker", "fixed"),
        (2, "major", "open"),
        (3, "major", "dismissed"),
        (4, "nit", "nit"),
    ] {
        f.sql(&format!(
            "INSERT INTO findings (task_id, step_idx, round, attempt_id, finding, severity, claim,
                                   evidence, fix, status, created_at, updated_at, phase)
             VALUES ('aaaaaaaaaa', 1, 1, 6, 'F{n}', '{severity}', 'c', 'e', 'f', '{status}', '{T}',
                     '{T}', 'review')"
        ));
    }
    f.later(Duration::days(2));

    let got = f.store.finished_attempts().await.unwrap();
    let short: Vec<_> = got
        .iter()
        .map(|a| (a.agent.as_str(), a.verified, a.findings))
        .collect();
    assert_eq!(short, [("gpt", false, 0), ("opus", true, 2)]);
    assert_eq!(got[0].title, "Add the parser");
    assert_eq!(got[0].files, ["src/a.rs"]);

    f.later(Duration::days(HISTORY_DAYS));
    assert_eq!(f.store.finished_attempts().await.unwrap(), []);
}

fn request(id: u32, kind: &str, status: &str, by: &str) -> String {
    format!(
        "INSERT INTO approvals (id, task_id, agent, kind, status, tool, summary, decided_by,
                                created_at, expires_at, decided_at)
         VALUES ({id}, 'aaaaaaaaaa', 'opus', '{kind}', '{status}', 'Bash', 'cargo test {id}', '{by}',
                 '{T}', '{T}', '{T}')"
    )
}

#[tokio::test]
async fn only_the_users_own_answers_count() {
    let f = Fixture::new().await;
    f.sql(&request(1, "command", "allowed", "user"));
    f.sql(&request(2, "command", "denied", "user"));
    f.sql(&request(3, "command", "allowed", "chef"));
    f.sql(&request(4, "question", "answered", "user"));
    f.sql(&request(5, "command", "expired", "timeout"));
    f.later(Duration::days(2));
    let got = f.store.user_answers().await.unwrap();
    let short: Vec<_> = got
        .iter()
        .map(|a| (a.summary.as_str(), a.allowed))
        .collect();
    assert_eq!(short, [("cargo test 1", true), ("cargo test 2", false)]);
}

#[tokio::test]
async fn forgetting_is_for_good() {
    let f = Fixture::new().await;
    f.learn(HERE, "first").await;
    f.learn(HERE, "second").await;
    let first = f.store.lessons(None).await.unwrap()[1].id;
    assert!(f.store.forget_lesson(first).await.unwrap());
    assert!(!f.store.forget_lesson(first).await.unwrap());
    assert_eq!(f.texts(None).await, ["second"]);

    f.step(1, "Add the parser");
    f.attempt(1, 1, "gpt", "succeeded", true);
    f.sql(&request(1, "command", "allowed", "user"));
    f.later(Duration::days(2));
    assert_eq!(f.store.finished_attempts().await.unwrap().len(), 1);
    assert_eq!(f.store.forget_everything().await.unwrap(), 1);
    assert_eq!(f.texts(None).await, Vec::<String>::new());
    assert_eq!(f.store.finished_attempts().await.unwrap(), []);
    assert_eq!(f.store.user_answers().await.unwrap(), []);
}
