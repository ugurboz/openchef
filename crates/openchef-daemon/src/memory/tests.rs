//! Chef's memory over a real store, and once end to end with a fake agent.

use std::time::Duration;

use openchef_engine::service::RunRequest;
use openchef_fake::Turn;
use time::OffsetDateTime;

use super::*;
use crate::quota::View;
use crate::router::QuotaSource;

const CFG: &str = "# my notes\n[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\n\
    [agents.opus]\nruntime = \"claude\"\nmodel = \"opus\"\npool = \"p\"\ntier = \"frontier\"\n";

struct NoQuota;

impl QuotaSource for NoQuota {
    fn view(&self) -> Arc<View> {
        Arc::new(View::default())
    }

    fn now(&self) -> OffsetDateTime {
        OffsetDateTime::now_utc()
    }
}

/// The memory over `store`, turned on.
pub(crate) fn memory(store: Store) -> Memory {
    let cfg = Config::parse(CFG).unwrap();
    Memory::new(store, Arc::new(QuotaRouter::new(&cfg, Arc::new(NoQuota))))
}

async fn open(dir: &Path) -> Memory {
    memory(Store::open(&dir.join("state.db")).await.unwrap())
}

fn answered(tool: &str, summary: &str, allowed: bool) -> UserAnswer {
    UserAnswer {
        tool: tool.into(),
        summary: summary.into(),
        allowed,
    }
}

#[test]
fn answers_are_counted_by_the_rule_that_would_cover_them() {
    let got = answers(&[
        answered("Bash", "npm test -- a", true),
        answered("Bash", "npm test -- b", true),
        answered("Bash", "git push origin main", false),
        answered("mcp__mail__send", "{\"to\":\"x\"}", true),
        answered("mcp__mail__send", "{\"to\":\"y\"}", false),
        answered("mcp__mail__send", "{\"to\":\"z\"}", false),
        // Nothing a rule could name.
        answered("Bash", "$X", true),
    ]);
    let short: Vec<_> = got
        .iter()
        .map(|a| (a.what.as_str(), a.allowed, a.denied))
        .collect();
    assert_eq!(
        short,
        [
            ("mcp__mail__send", 1, 2),
            ("Bash(npm test:*)", 2, 0),
            ("Bash(git push:*)", 0, 1),
        ]
    );
}

/// Many finished tasks do not push out what was kept on purpose, and the other way round.
#[test]
fn notes_kept_on_purpose_leave_room_for_what_tasks_taught() {
    let lesson = |text: &str, task: bool| Lesson {
        id: 0,
        repo_root: "/repo".into(),
        task_id: task.then(|| TaskId::generate().unwrap()),
        text: text.into(),
        created_at: OffsetDateTime::UNIX_EPOCH,
    };
    let all: Vec<Lesson> = (0..6)
        .flat_map(|i| {
            [
                lesson(&format!("t{i}"), true),
                lesson(&format!("k{i}"), false),
            ]
        })
        .collect();
    assert_eq!(rendered(&all), "- k0\n- k1\n- k2\n- t0\n- t1\n");
    assert_eq!(rendered(&all[..3]), "- k0\n- t0\n- t1\n", "no empty places");
}

/// Off, nothing is written and nobody hears anything; what was kept stays, and is told
/// again once it is on.
#[tokio::test]
async fn the_switch_silences_the_memory_and_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    std::fs::write(&file, CFG).unwrap();
    let m = open(dir.path()).await;
    let here = vec![PathBuf::from("/repo")];
    m.remember(&here[0], None, "Run make check.").await.unwrap();

    m.switch(file.clone(), false).await.unwrap();
    assert!(m.remember(&here[0], None, "More.").await.is_err());
    assert_eq!(m.for_chef(&here).await, "");
    let listed = m.list().await.unwrap();
    assert!(!listed.enabled);
    assert_eq!(listed.lessons.len(), 1);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# my notes\n"), "{text}");
    assert!(!Config::parse(&text).unwrap().memory.enabled);

    m.switch(file, true).await.unwrap();
    assert!(m.for_chef(&here).await.contains("- Run make check."));
    assert_eq!(m.forget_everything().await.unwrap(), 1);
    assert_eq!(m.for_chef(&here).await, "");
}

/// #334 end to end: a finished task leaves a lesson and a track record, and the planner of
/// the project's next task reads the lesson.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_planner_reads_what_a_task_taught() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let mut memory = None;
    let (s, fake) = crate::chef::tests::service_with(dir.path(), |deps| {
        let m = super::tests::memory(deps.engine.store.clone());
        deps.engine.lessons = Some(m.lessons());
        deps.tap = Some(Arc::new(m.tap()));
        memory = Some(m);
    })
    .await;
    let m = memory.unwrap();
    let request = |prompt: &str, verify: Option<&str>| RunRequest {
        prompt: prompt.into(),
        dir: project.clone(),
        verify: verify.map(str::to_owned),
        ..RunRequest::default()
    };

    fake.push([Turn::editing("added", |dir| {
        std::fs::write(dir.join("parser.txt"), "x\n").map_err(|e| e.to_string())
    })]);
    let first = s
        .run(request("Add the parser", Some("exit 0")))
        .await
        .unwrap();
    let learned = async {
        while m.list().await.unwrap().lessons.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), learned)
        .await
        .unwrap();
    let listed = m.list().await.unwrap();
    assert_eq!(
        listed.lessons[0].text,
        "Add the parser: done.\nChecks that passed: `exit 0`."
    );
    assert_eq!(listed.lessons[0].task, Some(first.id.to_string()));
    // Carrying a change over after a conflict teaches nothing its task did not.
    let store = &m.store;
    let done = store.task(&first.id).await.unwrap();
    assert!(super::lesson::of(store, &done).await.unwrap().is_some());
    let _set = store.set_combines(&first.id, &first.id).await.unwrap();
    assert_eq!(super::lesson::of(store, &done).await.unwrap(), None);

    let before = fake.turns().len();
    let _second = s
        .pipeline(request("Make the parser faster", None), false)
        .await
        .unwrap();
    let planning = async {
        while fake.turns().len() == before {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), planning)
        .await
        .unwrap();
    let prompt = &fake.turns()[before];
    assert!(
        prompt.contains("- Add the parser: done. Checks that passed: `exit 0`.\n"),
        "{prompt}"
    );
    s.stop(Duration::from_secs(10)).await.unwrap();
}
