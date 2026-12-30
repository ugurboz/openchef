//! Chef's tests.

#![allow(clippy::unwrap_used, clippy::panic, reason = "tests")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use openchef_core::{ChefMoveKind, Effort, TaskId};
use openchef_engine::{Agent, DynRuntime, Event, EventKind, Runtimes, Sink};
use openchef_fake::{FakeRuntime, Turn};
use openchef_quota::Health;
use openchef_runtime::{BoxFuture, SessionSpec, Usage};

use tokio_util::sync::CancellationToken;

use super::{
    Chef, ChefTap, Economy, Kitchen, NoTools, ROTATE_AT, Recent, SUMMARY_PROMPT, Settings, Status,
};

/// Records every digest's triggers; the digest text names them. The agent the
/// router would pick and the pools' room can change while Chef runs.
struct TestKitchen {
    dir: tempfile::TempDir,
    whys: Arc<Mutex<Vec<Vec<String>>>>,
    agent: Arc<Mutex<Agent>>,
    room: Arc<Mutex<(Health, f64)>>,
    pools: Arc<Mutex<Vec<Option<String>>>>,
    /// Who `successor` names, or why nobody (`Err`).
    heir: Arc<Mutex<Result<Agent, String>>>,
    /// Chef's own lines, per conversation.
    told: Arc<Mutex<Vec<(i64, String)>>>,
    /// Answers Chef gave without `say`, per conversation.
    answered: Arc<Mutex<Vec<(i64, String)>>>,
    /// A pool that ran out, whatever `room` says for the others.
    empty: Arc<Mutex<Option<String>>>,
    /// The agent whose CLI the user turned off.
    off: Arc<Mutex<Option<String>>>,
    /// Chef's moves: kind, from, to.
    moves: Arc<Mutex<Vec<(ChefMoveKind, String, String)>>>,
    /// What Chef's sessions reported for quota tracking, by pool.
    metered: Arc<Mutex<Vec<(String, openchef_runtime::EventBody)>>>,
    /// The folder each session was opened for (D-089).
    specs: Arc<Mutex<Vec<Option<std::path::PathBuf>>>>,
    /// The conversations each turn was briefed on, when any (D-089).
    briefs: Arc<Mutex<Vec<Vec<i64>>>>,
    /// The conversation every task was started from.
    home: Arc<Mutex<Option<i64>>>,
    /// The conversations whose project Chef's tools acted in, one after the other.
    acts: Arc<Mutex<Vec<Option<i64>>>>,
    /// What the user was asked about a move, and whether the question still stands (D-155).
    questions: Questions,
    /// Their answer, once given.
    move_now: Arc<Mutex<Option<bool>>>,
}

type Questions = Arc<Mutex<Vec<(i64, String, tokio_util::sync::CancellationToken)>>>;

fn chef_agent(name: &str, pool: &str) -> Agent {
    Agent {
        name: name.into(),
        runtime: "claude".into(),
        model: Some("opus".into()),
        pool: pool.into(),
        effort: Some(Effort::Medium),
    }
}

impl Kitchen for TestKitchen {
    fn heard(&self, acting: Option<crate::chef::Acting>) {
        let mut acts = self.acts.lock().unwrap();
        acts.push(acting.map(|a| a.conversation));
    }

    fn agent(&self) -> Result<Agent, String> {
        Ok(self.agent.lock().unwrap().clone())
    }

    fn successor(
        &self,
        leaving_pool: &str,
        _preferred: Option<&str>,
    ) -> Result<Agent, (String, Option<time::OffsetDateTime>)> {
        match self.heir.lock().unwrap().clone() {
            Ok(a) if a.pool != leaving_pool => Ok(a),
            Ok(_) => Err(("only the leaving pool".into(), None)),
            Err(why) => Err((why, None)),
        }
    }

    fn announce(&self, conversation: i64, text: String) {
        self.told.lock().unwrap().push((conversation, text));
    }

    fn answer(&self, conversation: i64, text: String) {
        self.answered.lock().unwrap().push((conversation, text));
    }

    fn moved(&self, kind: ChefMoveKind, from: &Agent, to: &Agent, _why: &str) {
        self.moves
            .lock()
            .unwrap()
            .push((kind, from.name.clone(), to.name.clone()));
    }

    fn cheaper(&self, agent: &Agent) -> Option<Agent> {
        Some(Agent {
            name: "cheap".into(),
            model: Some("sonnet".into()),
            ..agent.clone()
        })
    }

    fn ask_move(
        &self,
        conversation: i64,
        question: String,
        cancel: tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'static, Option<bool>> {
        let entry = (conversation, question, cancel.clone());
        self.questions.lock().unwrap().push(entry);
        let answer = Arc::clone(&self.move_now);
        Box::pin(async move {
            while !cancel.is_cancelled() {
                let given = answer.lock().unwrap().take();
                if given.is_some() {
                    return given;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            None
        })
    }

    fn spec(
        &self,
        a: &Agent,
        dir: Option<&std::path::Path>,
        connectors: bool,
    ) -> Result<SessionSpec, String> {
        self.specs
            .lock()
            .unwrap()
            .push(dir.map(std::path::Path::to_path_buf));
        Ok(SessionSpec {
            dir: self.dir.path().to_path_buf(),
            model: a.model.clone(),
            effort: a.effort,
            mode: openchef_core::PermissionMode::Plan,
            deny_rules: Vec::new(),
            ask_rules: Vec::new(),
            web_access: false,
            own_setup: Some(openchef_runtime::OwnSetup {
                connectors,
                after: None,
            }),
            env: Vec::new(),
            approver: Arc::new(NoTools),
            ask_user: None,
            log_path: None,
            on_spawn: None,
            confine: None,
            read_dirs: Vec::new(),
        })
    }

    fn digest(
        &self,
        why: Vec<String>,
        tools: Recent,
        ended: Vec<String>,
    ) -> BoxFuture<'static, String> {
        self.whys.lock().unwrap().push(why.clone());
        Box::pin(async move {
            format!(
                "DIGEST {} | tools {tools:?} | ended {ended:?}",
                why.join("; ")
            )
        })
    }

    fn chef_pool(&self, pool: Option<String>) {
        self.pools.lock().unwrap().push(pool);
    }

    fn room(&self, pool: &str) -> (Health, f64) {
        if self.empty.lock().unwrap().as_deref() == Some(pool) {
            return (Health::Exhausted, 0.0);
        }
        *self.room.lock().unwrap()
    }

    fn turned_off(&self, agent: &Agent) -> bool {
        self.off.lock().unwrap().as_deref() == Some(agent.name.as_str())
    }

    fn release(&self) {}

    fn homes(
        &self,
        tasks: Vec<TaskId>,
    ) -> BoxFuture<'static, std::collections::HashMap<TaskId, i64>> {
        let home = *self.home.lock().unwrap();
        Box::pin(async move { tasks.into_iter().zip(home).collect() })
    }

    fn memory(&self, conversations: Vec<i64>) -> BoxFuture<'static, String> {
        if !conversations.is_empty() {
            self.briefs.lock().unwrap().push(conversations);
        }
        Box::pin(async { String::new() })
    }

    fn metered(&self, pool: &str, ev: &openchef_runtime::Event) {
        self.metered
            .lock()
            .unwrap()
            .push((pool.to_owned(), ev.body.clone()));
    }
}

struct Rig {
    chef: Chef,
    fake: FakeRuntime,
    whys: Arc<Mutex<Vec<Vec<String>>>>,
    agent: Arc<Mutex<Agent>>,
    room: Arc<Mutex<(Health, f64)>>,
    pools: Arc<Mutex<Vec<Option<String>>>>,
    heir: Arc<Mutex<Result<Agent, String>>>,
    told: Arc<Mutex<Vec<(i64, String)>>>,
    answered: Arc<Mutex<Vec<(i64, String)>>>,
    empty: Arc<Mutex<Option<String>>>,
    off: Arc<Mutex<Option<String>>>,
    moves: Arc<Mutex<Vec<(ChefMoveKind, String, String)>>>,
    metered: Arc<Mutex<Vec<(String, openchef_runtime::EventBody)>>>,
    specs: Arc<Mutex<Vec<Option<std::path::PathBuf>>>>,
    briefs: Arc<Mutex<Vec<Vec<i64>>>>,
    home: Arc<Mutex<Option<i64>>>,
    acts: Arc<Mutex<Vec<Option<i64>>>>,
    questions: Questions,
    move_now: Arc<Mutex<Option<bool>>>,
    task: TaskId,
}

fn rig(settings: Settings) -> Rig {
    let fake = FakeRuntime::new("claude", []);
    let mut runtimes: Runtimes = std::collections::HashMap::new();
    runtimes.insert(
        "claude".into(),
        Arc::new(fake.clone()) as Arc<dyn DynRuntime>,
    );
    let whys = Arc::new(Mutex::new(Vec::new()));
    let agent = Arc::new(Mutex::new(chef_agent("chef", "claude-max")));
    let room = Arc::new(Mutex::new((Health::Green, 1.0)));
    let pools = Arc::new(Mutex::new(Vec::new()));
    let heir = Arc::new(Mutex::new(Err("no successor configured".to_owned())));
    let told = Arc::new(Mutex::new(Vec::new()));
    let answered = Arc::new(Mutex::new(Vec::new()));
    let empty = Arc::new(Mutex::new(None));
    let off = Arc::new(Mutex::new(None));
    let moves = Arc::new(Mutex::new(Vec::new()));
    let metered = Arc::new(Mutex::new(Vec::new()));
    let specs = Arc::new(Mutex::new(Vec::new()));
    let briefs = Arc::new(Mutex::new(Vec::new()));
    let home = Arc::new(Mutex::new(None));
    let questions = Questions::default();
    let move_now = Arc::new(Mutex::new(None));
    let acts = Arc::new(Mutex::new(Vec::new()));
    let kitchen = TestKitchen {
        acts: Arc::clone(&acts),
        questions: Arc::clone(&questions),
        move_now: Arc::clone(&move_now),
        home: Arc::clone(&home),
        specs: Arc::clone(&specs),
        briefs: Arc::clone(&briefs),
        dir: tempfile::tempdir().unwrap(),
        whys: Arc::clone(&whys),
        agent: Arc::clone(&agent),
        room: Arc::clone(&room),
        pools: Arc::clone(&pools),
        heir: Arc::clone(&heir),
        told: Arc::clone(&told),
        answered: Arc::clone(&answered),
        empty: Arc::clone(&empty),
        off: Arc::clone(&off),
        moves: Arc::clone(&moves),
        metered: Arc::clone(&metered),
    };
    Rig {
        acts,
        chef: Chef::start(Arc::new(kitchen), runtimes, settings),
        fake,
        whys,
        agent,
        room,
        pools,
        heir,
        told,
        answered,
        empty,
        off,
        moves,
        metered,
        specs,
        briefs,
        home,
        questions,
        move_now,
        task: TaskId::generate().unwrap(),
    }
}

fn settings(heartbeat: u64, stall_after: u64) -> Settings {
    Settings {
        heartbeat: Duration::from_secs(heartbeat),
        stall_after: Duration::from_secs(stall_after),
        reserve: 0.15,
        recheck: Duration::ZERO,
        auto_start: false,
        merge: openchef_config::MergePolicy::Auto,
    }
}

/// What the user said, as the chat hands it over.
fn said(id: i64, conversation: i64, folder: &str, text: &str) -> crate::chat::Said {
    crate::chat::Said {
        id,
        conversation,
        folder: folder.into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    }
}

impl Rig {
    /// The desk's task ends with `status`.
    fn ends(&self, status: &str) {
        let mut ev = Event::new(
            &self.task,
            time::OffsetDateTime::now_utc(),
            EventKind::TaskStatus,
        );
        ev.status = Some(status.into());
        ChefTap(self.chef.clone()).publish(ev);
    }

    fn publish(&self, kind: EventKind, attempt: Option<i64>) {
        let mut ev = Event::new(&self.task, time::OffsetDateTime::now_utc(), kind);
        ev.step = Some(1);
        ev.attempt = attempt;
        ChefTap(self.chef.clone()).publish(ev);
    }

    /// Waits until Chef's own line `line` was said.
    async fn until_told(&self, line: &str) {
        self.until(line, |_| {
            self.told.lock().unwrap().iter().any(|(_, t)| t == line)
        })
        .await;
    }

    async fn until(&self, what: &str, mut ok: impl FnMut(&Status) -> bool) -> Status {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let s = self.chef.status().await;
            if ok(&s) {
                return s;
            }
            assert!(tokio::time::Instant::now() < deadline, "{what}: {s:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// D-046: a trigger sends one digest; Chef's answer is its note; no turn follows while
/// nothing runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_trigger_sends_one_digest_and_quiet_when_idle() {
    let r = rig(settings(1, 60));
    r.fake.push([Turn::completed("all fine")]);
    r.publish(EventKind::Stagnated, None);
    let s = r
        .until("one turn", |s| s.turns == 1 && s.state == "idle")
        .await;
    assert_eq!(s.note.as_deref(), Some("all fine"));
    assert_eq!(s.agent.unwrap().name, "chef");
    let sent = r.fake.turns();
    assert!(sent[0].starts_with(super::SYSTEM), "the role comes first");
    assert!(sent[0].contains("step 1 stagnated"), "{}", sent[0]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(r.chef.status().await.turns, 1, "no heartbeat while idle");
    r.chef.stop().await;
}

/// A step that begins or ends asks nothing of Chef, and every turn reads its whole session
/// again: 32 of 37 such turns did nothing (2026-12-27). The heartbeat still looks.
#[tokio::test(flavor = "multi_thread")]
async fn a_step_boundary_alone_wakes_nobody() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("looked")]);
    r.publish(EventKind::StepStarted, None);
    r.publish(EventKind::StepFinished, None);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s = r.chef.status().await;
    assert_eq!((s.turns, s.state.as_str()), (0, "idle"));
    r.publish(EventKind::Stagnated, None);
    r.until("the breaker", |s| s.turns == 1).await;
    r.chef.stop().await;
}

/// A task that ends wakes Chef (found in the 2026-12-07 live test): it said it would
/// report and merge when the task is done, but a task's end triggered nothing and the
/// digest showed active tasks only. The ended task now reaches the digest; a task that
/// is still running or was cancelled does not wake Chef.
#[tokio::test(flavor = "multi_thread")]
async fn an_ended_task_wakes_chef_and_reaches_the_digest() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("merged it")]);
    let status = |s: &str| {
        let mut ev = Event::new(
            &r.task,
            time::OffsetDateTime::now_utc(),
            EventKind::TaskStatus,
        );
        ev.status = Some(s.into());
        ChefTap(r.chef.clone()).publish(ev);
    };
    status("running");
    status("cancelled");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        r.chef.status().await.turns,
        0,
        "no turn for running or cancelled"
    );
    status("done");
    r.until("a turn", |s| s.turns >= 1).await;
    let sent = r.fake.turns();
    let want = format!("task {} done", r.task);
    assert!(sent[0].contains(&want), "{}", sent[0]);
    assert!(
        sent[0].contains(&format!("ended [\"{}\"]", r.task)),
        "the ended task is in the digest: {}",
        sent[0]
    );
    r.chef.stop().await;
}

/// D-108, D-115: how a task stopped reaches the user even when Chef only wrote it down:
/// Chef is asked to tell them, then one plain line does. Its own note is never shown.
#[tokio::test(flavor = "multi_thread")]
async fn an_untold_outcome_reaches_the_user() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn::completed("hello"),
        Turn::completed("the tests fail; I suggest opus"),
        Turn::completed("nothing new"),
    ]);
    r.chef
        .said(crate::chat::Said {
            id: 41,
            conversation: 7,
            folder: "/p".into(),
            text: "hi".into(),
            choices: crate::chat::Choices::default(),
            name: None,
        })
        .await;
    r.until("first turn", |s| s.turns == 1 && s.state == "idle")
        .await;
    let mut ev = Event::new(
        &r.task,
        time::OffsetDateTime::now_utc(),
        EventKind::TaskStatus,
    );
    ev.status = Some("needs_attention".into());
    ChefTap(r.chef.clone()).publish(ev);
    // The second turn only wrote a note: Chef is asked, and writes a note again.
    r.until("asked to tell", |s| s.turns == 3 && s.state == "idle")
        .await;
    assert!(
        r.whys
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .any(|w| w.contains("has not heard how task")),
        "Chef was not asked"
    );
    assert_eq!(
        *r.told.lock().unwrap(),
        [(
            7,
            format!("Task {0} stopped or ended: `openchef report {0}`.", r.task)
        )]
    );
    r.chef.stop().await;
}

/// The retry limit is for a task that is stuck (seen live: the first and the last step of
/// one task stopped on the same broken check, and a third stop was the user's).
#[test]
fn a_verified_step_gives_the_retries_back() {
    use openchef_core::StepStatus::{Failed, Verified};
    let at = |s: i64| time::OffsetDateTime::from_unix_timestamp(s).unwrap();
    let step = |index, status, t| openchef_core::Step {
        task_id: "0123456789".parse().unwrap(),
        index,
        title: "s".into(),
        prompt: "p".into(),
        files: Vec::new(),
        builds_on: Vec::new(),
        cli: None,
        verify: None,
        importance: openchef_core::Importance::Normal,
        status,
        retries: 0,
        verified_commit: None,
        updated_at: at(t),
    };
    let did = |t, tool: &str, message: &str| openchef_store::ChefActionRow {
        at: at(t),
        agent: "opus".into(),
        tool: tool.into(),
        message: message.into(),
    };
    let done = [
        did(10, "retry", "again: a"),
        did(20, "retry", "again: b"),
        did(40, "retry", "again: c"),
        did(41, "retry", "refused: no"),
        did(42, "say", "hello"),
    ];
    let count = |steps: &[_], attempts: &[_], worked: &[i64]| {
        super::hands::tried(steps, &done, attempts, worked)
    };
    assert_eq!(count(&[step(1, Failed, 50)], &[], &[]), (3, 3));
    let steps = [step(1, Verified, 30), step(2, Failed, 50)];
    assert_eq!(count(&steps, &[], &[]), (1, 1));
    // Live: two models the CLI listed but could not run used the retries up, and the task
    // was the user's, who slept. Only the tries an agent worked in say the task is stuck.
    let attempt = |id: i64| openchef_core::Attempt {
        id,
        task_id: "0123456789".parse().unwrap(),
        step_index: 1,
        role: openchef_core::AttemptRole::Implement,
        agent: "opencode".into(),
        runtime: "opencode".into(),
        model: String::new(),
        pool: "opencode".into(),
        status: openchef_core::AttemptStatus::Failed,
        outcome: None,
        started_at: at(id),
        ended_at: None,
    };
    let attempts = [
        attempt(5),
        attempt(12),
        attempt(22),
        attempt(25),
        attempt(41),
    ];
    let failed = [step(1, Failed, 50)];
    assert_eq!(count(&failed, &attempts, &[5]), (0, 3));
    assert_eq!(count(&failed, &attempts, &[5, 25]), (1, 3));
}

/// A Chef that answers in plain text instead of with `say` still answers the user (seen
/// live: GPT, after Claude's limit); one that used `say` is not heard twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_plain_answer_reaches_the_user() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn::completed("three servers"),
        Turn::editing("my own note", |_| {
            std::thread::sleep(Duration::from_secs(1));
            Ok(())
        }),
    ]);
    let said = |id| crate::chat::Said {
        id,
        conversation: 7,
        folder: "/p".into(),
        text: "which servers?".into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said(41)).await;
    r.until("first turn", |s| s.turns == 1 && s.state == "idle")
        .await;
    r.chef.said(said(42)).await;
    r.until("the second runs", |s| s.state == "thinking").await;
    r.chef.spoke(7, "words".into()).await;
    r.until("second turn", |s| s.turns == 2 && s.state == "idle")
        .await;
    assert_eq!(
        *r.answered.lock().unwrap(),
        [(7, "three servers".to_owned())]
    );
    r.chef.stop().await;
}

/// A turn that works for a second and then ends with `note`.
fn working(note: &str) -> Turn {
    Turn::editing(note, |_| {
        // The tasks this worker thread holds go on meanwhile: Chef listens to its turn.
        tokio::task::block_in_place(|| std::thread::sleep(Duration::from_secs(1)));
        Ok(())
    })
}

/// D-134: what the user writes while Chef works reaches that turn, when its CLI takes it;
/// else the next one, and so does one Chef read but did not answer. Another
/// conversation's message always waits for its own session.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_reaches_the_turn_under_way() {
    for (takes, answers) in [(true, true), (true, false), (false, false)] {
        let r = rig(settings(60, 60));
        if takes {
            r.fake.take_added();
        }
        r.fake.push(["done", "next", "last", "more"].map(working));
        let said = |id, conversation, text: &str| crate::chat::Said {
            id,
            conversation,
            folder: "/p".into(),
            text: text.into(),
            choices: crate::chat::Choices::default(),
            name: None,
        };
        r.chef.said(said(41, 7, "build it")).await;
        r.until("the turn runs", |s| s.state == "thinking").await;
        r.chef.said(said(42, 7, "in red")).await;
        r.chef.said(said(43, 8, "elsewhere")).await;
        if answers {
            tokio::time::sleep(Duration::from_millis(300)).await;
            r.chef.spoke(7, "words".into()).await;
        }
        let turns = if answers { 2 } else { 3 };
        r.until("all turns", |s| s.state == "idle" && s.turns == turns)
            .await;
        let calls = r.fake.calls();
        let of = |kind| {
            calls
                .iter()
                .filter(|c| c.kind == kind)
                .map(|c| c.text.clone())
                .collect::<Vec<_>>()
        };
        let (added, turns) = (of(openchef_fake::CallKind::Add), r.fake.turns());
        if takes {
            assert_eq!(added.len(), 1, "{added:?}");
            assert!(added[0].contains("wrote while you work") && added[0].contains("in red"));
            let again = turns.iter().any(|t| t.contains("in red"));
            assert_eq!(again, !answers, "{turns:?}");
        } else {
            assert_eq!(added, Vec::<String>::new());
            assert!(turns[1].contains("in red"), "{turns:?}");
        }
        assert!(turns.iter().any(|t| t.contains("elsewhere")), "{turns:?}");
        r.chef.stop().await;
    }
}

/// D-134: an agent's request reaches Chef while it works, so the agent does not wait for
/// the end of a long turn; what Chef does meanwhile is there to show.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_reaches_the_turn_under_way() {
    let r = rig(settings(60, 60));
    r.fake.take_added();
    let mut work = working("done");
    work.events = vec![openchef_runtime::EventBody::ToolCall(
        openchef_runtime::ToolCall {
            id: "t1".into(),
            name: "Edit".into(),
            input: serde_json::json!({ "file_path": "/p/style.css" }),
            signature: "Edit:/p/style.css".into(),
        },
    )];
    r.fake.push([work, Turn::completed("not needed")]);
    r.publish(EventKind::Stagnated, None);
    r.until("Chef edits", |s| {
        s.doing.as_deref() == Some("editing style.css")
    })
    .await;
    let mut request = request_of(&r.task);
    request.chef = true;
    let mut ev = Event::new(
        &r.task,
        time::OffsetDateTime::now_utc(),
        EventKind::ApprovalRequested,
    );
    ev.approval = Some(request);
    ChefTap(r.chef.clone()).publish(ev);
    r.until("the turn ends", |s| s.turns == 1 && s.state == "idle")
        .await;
    let calls = r.fake.calls();
    let added = calls
        .iter()
        .find(|c| c.kind == openchef_fake::CallKind::Add)
        .unwrap();
    assert!(added.text.contains("request 1 waits"), "{}", added.text);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let s = r.chef.status().await;
    assert_eq!((s.turns, s.doing), (1, None), "no turn of its own");
    r.chef.stop().await;
}

/// D-134: esc stops the turn, not the session: the message is not asked again, the user
/// hears that it stopped, and Chef knows it when it next works.
#[tokio::test(flavor = "multi_thread")]
async fn the_user_stops_chefs_turn() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn {
            hang: true,
            ..Turn::default()
        },
        Turn::completed("hello"),
    ]);
    let said = |id, text: &str| crate::chat::Said {
        id,
        conversation: 7,
        folder: "/p".into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.interrupt().await; // nothing runs: nothing happens
    r.chef.said(said(41, "build it")).await;
    r.until("the turn runs", |s| s.state == "thinking").await;
    r.chef.interrupt().await;
    r.until("it stopped", |s| s.state == "idle" && s.turns == 1)
        .await;
    // As an answer: after a restart the message is not taken up again.
    assert_eq!(*r.answered.lock().unwrap(), [(7, "Stopped.".to_owned())]);
    r.chef.said(said(42, "something else")).await;
    r.until("the next turn", |s| s.state == "idle" && s.turns == 2)
        .await;
    assert_eq!(r.fake.turns().len(), 2);
    assert!(!r.fake.turns()[1].contains("build it"));
    assert!(
        r.whys.lock().unwrap()[1]
            .iter()
            .any(|w| w.contains("the user stopped your last turn"))
    );
    let opened = r.fake.calls();
    let opened = opened
        .iter()
        .filter(|c| c.kind == openchef_fake::CallKind::Open);
    assert_eq!(opened.count(), 1, "the session goes on");
    r.chef.stop().await;
}

/// #600: a task Chef tries again in a silent turn is not over: nobody is told yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_retried_task_is_not_told_as_ended() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::editing("retried; not telling yet", |_| {
        std::thread::sleep(Duration::from_secs(1));
        Ok(())
    })]);
    let mut ev = Event::new(
        &r.task,
        time::OffsetDateTime::now_utc(),
        EventKind::TaskStatus,
    );
    ev.status = Some("needs_attention".into());
    ChefTap(r.chef.clone()).publish(ev);
    r.until("the turn runs", |s| s.state == "thinking").await;
    let key = format!("retry {}", serde_json::json!({ "task": r.task.as_str() }));
    r.chef.acted(key, "retry: again".into()).await;
    r.until("the turn ended", |s| s.turns == 1 && s.state == "idle")
        .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(r.chef.status().await.turns, 1, "Chef is not asked to tell");
    r.chef.stop().await;
}

/// A task that ended while Chef's turn ran, and that Chef told of in that turn, is not
/// told again from the next turn's note (seen live: "I already wrote that").
#[tokio::test(flavor = "multi_thread")]
async fn an_outcome_told_in_the_running_turn_is_not_told_twice() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn::completed("hello"),
        Turn::editing("merged", |_| {
            std::thread::sleep(Duration::from_secs(2));
            Ok(())
        }),
        Turn::completed("already told"),
    ]);
    let said = crate::chat::Said {
        id: 41,
        conversation: 7,
        folder: "/p".into(),
        text: "hi".into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said).await;
    r.until("first turn", |s| s.turns == 1 && s.state == "idle")
        .await;
    r.publish(EventKind::Stagnated, None);
    r.until("second turn runs", |s| s.state == "thinking").await;
    let mut ev = Event::new(
        &r.task,
        time::OffsetDateTime::now_utc(),
        EventKind::TaskStatus,
    );
    ev.status = Some("done".into());
    ChefTap(r.chef.clone()).publish(ev);
    // The event reaches the actor before the call does.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let key = format!("say {}", serde_json::json!({ "about": r.task.as_str() }));
    r.chef.acted(key, "say: said".into()).await;
    r.until("third turn", |s| s.turns == 3 && s.state == "idle")
        .await;
    assert_eq!(*r.told.lock().unwrap(), []);
    r.chef.stop().await;
}

/// The heartbeat runs only while an attempt runs, at most once per period; a silent
/// attempt is reported once as stalled.
#[tokio::test(flavor = "multi_thread")]
async fn heartbeat_is_bounded_and_stalls_are_reported() {
    let r = rig(settings(2, 1));
    r.fake
        .push((0..10).map(|i| Turn::completed(format!("note {i}"))));
    r.publish(EventKind::AttemptStarted, Some(7));
    r.until("a stall", |_| {
        r.whys
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .any(|w| w.starts_with("stall:"))
    })
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let whys = r.whys.lock().unwrap().clone();
    let stalls = whys
        .iter()
        .flatten()
        .filter(|w| w.starts_with("stall:"))
        .count();
    assert_eq!(stalls, 1, "reported once: {whys:?}");
    let beats = whys.iter().flatten().filter(|w| *w == "heartbeat").count();
    assert!(beats <= 3, "at most one per 2 s: {whys:?}");
    r.publish(EventKind::AttemptEnded, Some(7));
    let before = r.until("settled", |s| s.state == "idle").await.turns;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(r.chef.status().await.turns, before, "idle again: no turns");
    r.chef.stop().await;
}

/// #195: an attempt stopped with its task (a cancel, a deferred turn Chef stopped) can
/// end without an `AttemptEnded` event; once the task ended, its silence is no stall.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_ended_leaves_no_stalled_attempt() {
    let r = rig(settings(600, 1));
    r.fake
        .push((0..5).map(|i| Turn::completed(format!("note {i}"))));
    r.publish(EventKind::AttemptStarted, Some(8));
    let mut ev = Event::new(
        &r.task,
        time::OffsetDateTime::now_utc(),
        EventKind::TaskStatus,
    );
    ev.status = Some("cancelled".into());
    ChefTap(r.chef.clone()).publish(ev);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let whys = r.whys.lock().unwrap().clone();
    assert!(
        !whys.iter().flatten().any(|w| w.starts_with("stall:")),
        "{whys:?}"
    );
    r.chef.stop().await;
}

/// A command an agent waits to run.
fn request_of(task: &TaskId) -> openchef_core::Approval {
    let now = time::OffsetDateTime::now_utc();
    openchef_core::Approval {
        id: 1,
        task_id: Some(task.clone()),
        conversation: None,
        agent: "opus".into(),
        kind: openchef_core::ApprovalKind::Command,
        status: openchef_core::ApprovalStatus::Pending,
        tool: Some("Bash".into()),
        summary: "cargo test".into(),
        options: Vec::new(),
        answer: None,
        decided_by: None,
        chef: false,
        resumed: false,
        created_at: now,
        expires_at: now + time::Duration::hours(1),
        decided_at: None,
        held_until: None,
        about: None,
        runs: None,
        purpose: None,
    }
}

/// #206: an attempt whose agent waits for a decision is not stalled, however long the
/// wait; once the request is settled, its silence counts again.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_a_decision_is_not_a_stall() {
    let r = rig(settings(600, 1));
    r.fake
        .push((0..5).map(|i| Turn::completed(format!("note {i}"))));
    let request = request_of(&r.task);
    let publish = |kind: EventKind, attempt: Option<i64>| {
        let mut ev = Event::new(&r.task, time::OffsetDateTime::now_utc(), kind);
        ev.step = Some(1);
        ev.attempt = attempt;
        ev.agent = Some("opus".into());
        if attempt.is_none() {
            ev.approval = Some(request.clone());
        }
        ChefTap(r.chef.clone()).publish(ev);
    };
    let stalls = || {
        r.whys
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .filter(|w| w.starts_with("stall:"))
            .count()
    };
    publish(EventKind::AttemptStarted, Some(7));
    publish(EventKind::ApprovalRequested, None);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(stalls(), 0, "{:?}", r.whys.lock().unwrap());
    publish(EventKind::ApprovalDecided, None);
    r.until("a stall after the decision", |_| stalls() == 1)
        .await;
    r.chef.stop().await;
}

/// The heartbeat counts from the start of the work when Chef had been idle: work that
/// has only just begun has nothing to look at yet.
#[tokio::test(flavor = "multi_thread")]
async fn work_that_just_began_gets_no_heartbeat() {
    let r = rig(settings(4, 600));
    r.fake
        .push((0..3).map(|i| Turn::completed(format!("note {i}"))));
    r.publish(EventKind::AttemptStarted, Some(9));
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(r.chef.status().await.turns, 0, "{:?}", r.whys.lock());
    r.until("the heartbeat", |s| s.turns == 1).await;
    r.chef.stop().await;
}

/// A task the engine parked after an error of its own says nothing of its attempt: it
/// runs no more, so no stall is reported and no heartbeat goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_parked_task_leaves_no_stalled_attempt() {
    let r = rig(settings(1, 1));
    r.fake
        .push((0..9).map(|i| Turn::completed(format!("note {i}"))));
    r.publish(EventKind::AttemptStarted, Some(8));
    r.ends("needs_attention");
    r.until("a turn", |s| s.turns >= 1 && s.state == "idle")
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let whys = r.whys.lock().unwrap().clone();
    assert!(
        !whys
            .iter()
            .flatten()
            .any(|w| w.starts_with("stall:") || w == "heartbeat"),
        "{whys:?}"
    );
    r.chef.stop().await;
}

/// D-089, D-113: each conversation has its own session, in its project: a message in
/// another conversation, of the same project too, or `set_project` opens one; each
/// session is told where its conversation left off.
#[tokio::test(flavor = "multi_thread")]
async fn chef_follows_the_project_and_is_briefed_once_per_session() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn::completed("a"),
        Turn::completed("b"),
        Turn::completed("c"),
        Turn::completed("d"),
        Turn::completed("e"),
    ]);
    let said = |conversation: i64, folder: &str| crate::chat::Said {
        id: 41,
        conversation,
        folder: folder.into(),
        text: "hi".into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said(1, "/p/a")).await;
    r.until("first turn", |s| s.turns == 1).await;
    r.chef.said(said(1, "/p/a")).await;
    r.until("second turn", |s| s.turns == 2).await;
    r.chef.said(said(2, "/p/b")).await;
    r.until("third turn", |s| s.turns == 3).await;
    r.chef.moved(said(3, "/p/c")).await;
    // The move itself starts the fourth turn (#459).
    r.until("fourth turn", |s| s.turns == 4).await;
    r.chef.said(said(4, "/p/c")).await;
    r.until("fifth turn", |s| s.turns == 5).await;
    let dirs: Vec<Option<std::path::PathBuf>> = ["/p/a", "/p/b", "/p/c", "/p/c"]
        .iter()
        .map(|d| Some(std::path::PathBuf::from(d)))
        .collect();
    assert_eq!(*r.specs.lock().unwrap(), dirs, "one session per project");
    assert_eq!(
        *r.briefs.lock().unwrap(),
        vec![vec![1], vec![2], vec![3], vec![4]],
        "one session per conversation, briefed once"
    );
    r.chef.stop().await;
}

/// D-062: when Chef's pool runs out it moves to the successor before the next turn,
/// and the conversation hears who took over.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_pool_hands_chef_to_its_successor() {
    let r = rig(settings(60, 60));
    // The middle turn is the old session's summary as Chef moves.
    r.fake.push([
        Turn::completed("first"),
        Turn::completed("summary"),
        Turn::completed("second"),
    ]);
    let said = |text: &str| crate::chat::Said {
        id: 41,
        conversation: 7,
        folder: "/p".into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said("hello")).await;
    r.until("first turn", |s| s.turns == 1).await;
    *r.heir.lock().unwrap() = Ok(chef_agent("gem", "gemini"));
    *r.empty.lock().unwrap() = Some("claude-max".into());
    r.chef.said(said("still there?")).await;
    let s = r.until("second turn", |s| s.turns == 2).await;
    assert_eq!(s.agent.unwrap().name, "gem");
    let told = r.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, 7);
    assert!(
        told[0]
            .1
            .starts_with("gem (opus) took over as Chef: claude-max ran out"),
        "{told:?}"
    );
    // #167: the move is recorded for the reports too.
    assert_eq!(
        *r.moves.lock().unwrap(),
        [(ChefMoveKind::Successor, "chef".into(), "gem".into())]
    );
    r.chef.stop().await;
}

/// With no network every agent fails in turn, and Chef goes from one to the next (seen
/// live: eleven "took over" lines in an hour). After the first move the conversation
/// hears only of the agent that answers.
#[tokio::test(flavor = "multi_thread")]
async fn moves_that_lead_to_no_answer_are_not_told() {
    let r = rig(Settings {
        recheck: Duration::from_secs(60),
        ..settings(60, 60)
    });
    *r.heir.lock().unwrap() = Ok(chef_agent("gem", "gemini"));
    let takeovers = |told: &[(i64, String)]| -> Vec<String> {
        told.iter()
            .filter_map(|(_, t)| t.split_once(" took over").map(|(n, _)| n.to_owned()))
            .collect()
    };
    let (told, before) = (Arc::clone(&r.told), Arc::new(Mutex::new(Vec::new())));
    let seen = Arc::clone(&before);
    r.fake.push([
        failing(),
        failing(),
        Turn::editing("hello", move |_| {
            *seen.lock().unwrap() = takeovers(&told.lock().unwrap());
            Ok(())
        }),
    ]);
    r.chef.said(said(41, 7, "/p", "hello?")).await;
    r.until("the first move", |s| {
        s.agent.as_ref().is_some_and(|a| a.name == "gem")
    })
    .await;
    *r.heir.lock().unwrap() = Ok(chef_agent("gpt", "chatgpt"));
    r.until("an answer", |s| s.note.as_deref() == Some("hello"))
        .await;
    assert_eq!(*before.lock().unwrap(), ["gem (opus)"], "the second move");
    let told = r.told.lock().unwrap().clone();
    assert_eq!(takeovers(&told), ["gem (opus)", "gpt (opus)"], "{told:?}");
    r.chef.stop().await;
}

/// The successor that takes over for a message in another project works there, not in
/// the project Chef leaves, and is not told the other conversation's summary.
#[tokio::test(flavor = "multi_thread")]
async fn a_successor_opens_in_the_project_of_the_message() {
    let r = rig(settings(60, 60));
    r.fake
        .push([Turn::completed("about project a"), Turn::completed("b")]);
    r.chef.said(said(41, 1, "/p/a", "hello")).await;
    r.until("first turn", |s| s.turns == 1).await;
    *r.heir.lock().unwrap() = Ok(chef_agent("gem", "gemini"));
    *r.empty.lock().unwrap() = Some("claude-max".into());
    r.chef.said(said(42, 2, "/p/b", "and here?")).await;
    r.until("second turn", |s| s.turns == 2).await;
    let dirs = ["/p/a", "/p/b"].map(|d| Some(std::path::PathBuf::from(d)));
    assert_eq!(*r.specs.lock().unwrap(), dirs);
    let sent = r.fake.turns();
    assert!(!sent[1].contains("about project a"), "{}", sent[1]);
    r.chef.stop().await;
}

/// D-131: Chef leaves a CLI the user turns off before its next turn. With no other CLI it
/// says so, never that quota is missing, and answers as soon as one is on again.
#[tokio::test(flavor = "multi_thread")]
async fn chef_leaves_a_cli_that_is_turned_off() {
    let r = rig(settings(60, 60));
    let said = |text: &str| crate::chat::Said {
        id: 41,
        conversation: 7,
        folder: "/p".into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.fake.push([
        Turn::completed("first"),
        Turn::completed("second"),
        Turn::completed("third"),
        Turn::completed("fourth"),
    ]);
    r.chef.said(said("hello")).await;
    r.until("first turn", |s| s.turns == 1).await;

    let nobody = format!(
        "no other agent can be Chef now (gem: {})",
        crate::router::TURNED_OFF
    );
    *r.heir.lock().unwrap() = Err(nobody);
    *r.off.lock().unwrap() = Some("chef".into());
    r.chef.said(said("still there?")).await;
    r.until("it waits", |s| s.state.starts_with("waiting"))
        .await;
    let told = r.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].1.contains("turned off") && !told[0].1.contains("quota"),
        "{told:?}"
    );

    *r.heir.lock().unwrap() = Ok(chef_agent("gem", "gemini"));
    r.chef.recheck().await;
    let s = r.until("second turn", |s| s.turns >= 2).await;
    assert_eq!(s.agent.unwrap().name, "gem");
    let told = r.told.lock().unwrap().clone();
    assert!(
        told[1]
            .1
            .contains("took over as Chef: you turned claude off"),
        "{told:?}"
    );
    r.chef.stop().await;
}

/// D-062: a session that fails at once is retried with a growing pause, never in a
/// tight loop.
#[tokio::test(flavor = "multi_thread")]
async fn failing_turns_back_off() {
    let r = rig(settings(60, 60));
    r.chef
        .said(crate::chat::Said {
            id: 41,
            conversation: 1,
            folder: "/p".into(),
            text: "hi".into(),
            choices: crate::chat::Choices::default(),
            name: None,
        })
        .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let turns = r.chef.status().await.turns;
    assert!(
        (1..=3).contains(&turns),
        "2 s then 4 s apart, not a spin: {turns}"
    );
    r.chef.stop().await;
}

/// D-122: a message the last daemon stopped on is answered by the next one, which is told
/// to look before it acts again.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_left_by_the_last_daemon_is_answered() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("answered late")]);
    r.chef.left(Vec::new(), Vec::new()).await;
    let said = crate::chat::Said {
        id: 6,
        conversation: 7,
        folder: "/p".into(),
        text: "tidy up the tasks".into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.left(vec![said], Vec::new()).await;
    r.until("answered", |s| s.note.as_deref() == Some("answered late"))
        .await;
    let heard = &r.fake.turns()[0];
    assert!(
        heard.contains("tidy up the tasks") && heard.contains("before you answered message 6"),
        "{heard}"
    );
    r.chef.stop().await;
}

/// Found live: a task was done seconds before the daemon was killed. The next Chef never
/// heard of it, did not merge it and said that all the work was in.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_ended_as_the_last_daemon_died_reaches_chef() {
    let d = Desk::open().await;
    d.s.cancel(&d.task.id).await.unwrap();
    let mut task = d.s.get(&d.task.id).await.unwrap().task;
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("merged it")]);
    // What the user stopped themselves, or what still runs, is no news.
    r.chef.left(Vec::new(), vec![task.clone()]).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.chef.status().await.turns, 0);
    task.status = openchef_core::TaskStatus::Done;
    let id = task.id.clone();
    r.chef.left(Vec::new(), vec![task]).await;
    r.until("a turn", |s| s.turns >= 1).await;
    let heard = &r.fake.turns()[0];
    for want in [
        format!("task {id} done"),
        format!("before you told the user about task {id}"),
        format!("ended [\"{id}\"]"),
    ] {
        assert!(heard.contains(&want), "{want}: {heard}");
    }
    r.chef.stop().await;
    d.close().await;
}

/// A task the new daemon parks at its start is told by its event; the look at what the
/// last daemon left must not tell it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_chef_hears_of_at_the_start_is_told_once() {
    let d = Desk::open().await;
    let mut task = d.s.get(&d.task.id).await.unwrap().task;
    task.status = openchef_core::TaskStatus::NeedsAttention;
    let r = rig(settings(60, 60));
    // The first turn is under way when the look comes.
    r.fake.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let now = time::OffsetDateTime::now_utc();
    let mut ev = Event::new(&task.id, now, EventKind::TaskStatus);
    ev.status = Some("needs_attention".into());
    ChefTap(r.chef.clone()).publish(ev);
    r.until("a turn", |s| s.state == "thinking").await;
    r.chef.left(Vec::new(), vec![task]).await;
    r.chef.interrupt().await;
    r.until("the turn over", |s| s.turns == 1 && s.state == "idle")
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(r.chef.status().await.turns, 1, "{:?}", r.whys.lock());
    r.chef.stop().await;
    d.close().await;
}

/// #598: when Chef's turns keep failing, the waiting conversation hears why, once per
/// message; a new message is tried at once and answered when the cause is gone.
#[tokio::test(flavor = "multi_thread")]
async fn failing_turns_are_told_once_and_the_message_is_kept() {
    let r = rig(settings(60, 60));
    let said = |id, text: &str| crate::chat::Said {
        id,
        conversation: 7,
        folder: "/p".into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said(41, "hello")).await;
    r.until("one quiet retry, then told", |s| s.turns >= 2)
        .await;
    let told = r.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, 7);
    assert!(
        told[0].1.starts_with("I cannot answer now: chef failed ("),
        "{told:?}"
    );
    // The pause is 4 s by now: a new message does not wait for it, and is told too.
    let asked = std::time::Instant::now();
    r.chef.said(said(42, "are you there?")).await;
    r.until("tried at once", |s| s.turns >= 3).await;
    assert!(asked.elapsed() < Duration::from_secs(3));
    assert_eq!(r.told.lock().unwrap().len(), 2);
    r.fake.push([Turn::completed("back")]);
    r.chef.said(said(43, "again")).await;
    r.until("answered", |s| s.note.as_deref() == Some("back"))
        .await;
    assert_eq!(r.told.lock().unwrap().len(), 2, "nothing more to tell");
    r.chef.stop().await;
}

/// The router picks another home for Chef as pools drain (seen live: after a step down the
/// ladder the user read "gemini is back as Chef", who never was; without one, nothing).
#[tokio::test(flavor = "multi_thread")]
async fn a_new_home_is_told_as_a_takeover() {
    let r = rig(settings(600, 600));
    r.fake
        .push((0..8).map(|i| Turn::completed(format!("t{i}"))));
    let ask = async |text: &str, turns: u32| {
        let said = crate::chat::Said {
            id: 41,
            conversation: 4,
            folder: "/p".into(),
            text: text.into(),
            choices: crate::chat::Choices::default(),
            name: None,
        };
        r.chef.said(said).await;
        r.until(text, |s| s.turns >= turns && s.state == "idle")
            .await;
    };
    ask("one", 1).await;
    // A step down the ladder, then another agent is home.
    *r.room.lock().unwrap() = (Health::Green, 0.05);
    ask("two", 2).await;
    *r.room.lock().unwrap() = (Health::Green, 0.72);
    *r.agent.lock().unwrap() = chef_agent("gem", "google");
    ask("three", 3).await;
    // The first one again, with no step down in between.
    *r.agent.lock().unwrap() = chef_agent("chef", "claude-max");
    ask("four", 4).await;
    let told: Vec<String> = r.told.lock().unwrap().iter().map(|t| t.1.clone()).collect();
    assert_eq!(
        told,
        [
            "gem is Chef now: google has 72 % left.",
            "chef is Chef now: claude-max has 72 % left.",
        ]
    );
    let kinds: Vec<ChefMoveKind> = r.moves.lock().unwrap().iter().map(|m| m.0).collect();
    assert_eq!(
        kinds,
        [
            ChefMoveKind::LadderStep,
            ChefMoveKind::Successor,
            ChefMoveKind::Successor,
        ]
    );
    r.chef.stop().await;
}

/// On a pool that is low already Chef opens on the cheaper model at once: seen live, it
/// opened its strongest one and paid for a second session two minutes later.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_opens_on_the_ladder() {
    let r = rig(settings(600, 600));
    *r.room.lock().unwrap() = (Health::Green, 0.05);
    r.fake
        .push([Turn::completed("one"), Turn::completed("two")]);
    for turn in [1, 2] {
        r.chef.said(said(41, 4, "/p", "go on")).await;
        let s = r
            .until("a turn", |s| s.turns == turn && s.state == "idle")
            .await;
        assert_eq!(s.agent.unwrap().name, "cheap");
    }
    assert_eq!(r.specs.lock().unwrap().len(), 1);
    let moves = r.moves.lock().unwrap().clone();
    let step = (ChefMoveKind::LadderStep, "chef".into(), "cheap".into());
    assert_eq!(moves, [step], "the reports show it once");
    r.chef.stop().await;
}

/// D-063, D-149: down the ladder Chef thinks one level lower from its next session on,
/// then moves to a cheaper model of its pool; when the pool recovers it is back home and
/// says so.
#[tokio::test(flavor = "multi_thread")]
async fn the_ladder_lowers_effort_then_model_and_comes_back() {
    let r = rig(settings(600, 600));
    r.fake
        .push((0..12).map(|i| Turn::completed(format!("t{i}"))));
    let agent_after = async |conversation: i64, turns: u32| {
        r.chef.said(said(41, conversation, "/p", "go on")).await;
        let what = format!("turn {turns}");
        let s = r.until(&what, |s| s.turns >= turns && s.state == "idle");
        let agent = s.await.agent.unwrap();
        (agent.name, agent.effort)
    };
    let home = ("chef".to_owned(), Some(Effort::Medium));
    let low = ("chef".to_owned(), Some(Effort::Low));
    assert_eq!(agent_after(4, 1).await, home);
    *r.room.lock().unwrap() = (Health::Green, 0.10);
    assert_eq!(agent_after(4, 2).await, home, "not worth a new session");
    assert_eq!(r.specs.lock().unwrap().len(), 1);
    assert_eq!(agent_after(5, 3).await, low, "a session that opens anyway");
    *r.room.lock().unwrap() = (Health::Green, 0.05);
    assert_eq!(agent_after(5, 4).await.0, "cheap");
    *r.room.lock().unwrap() = (Health::Green, 0.9);
    assert_eq!(agent_after(5, 5).await, home);
    let told = r.told.lock().unwrap().clone();
    let back = "chef is back as Chef.".to_owned();
    assert_eq!(told, [(4, back.clone()), (5, back)]);
    // #167: each step down and the way back are recorded for the reports.
    let kinds: Vec<(ChefMoveKind, String)> = r
        .moves
        .lock()
        .unwrap()
        .iter()
        .map(|(k, _, to)| (*k, to.clone()))
        .collect();
    assert_eq!(
        kinds,
        [
            (ChefMoveKind::LadderStep, "chef".into()),
            (ChefMoveKind::LadderStep, "cheap".into()),
            (ChefMoveKind::BackHome, "chef".into()),
        ]
    );
    r.chef.stop().await;
}

impl Rig {
    /// The user writes and Chef answers: the agent it did so on.
    async fn talks(&self, turn: u32) -> String {
        self.chef.said(said(41, 4, "/p", "go on")).await;
        let s = self.until("a turn", |s| s.turns >= turn && s.state == "idle");
        s.await.agent.unwrap().name
    }

    /// The questions about a move that still stand.
    fn open_questions(&self) -> Vec<String> {
        let asked = self.questions.lock().unwrap();
        let open = asked.iter().filter(|(_, _, c)| !c.is_cancelled());
        open.map(|(_, text, _)| text.clone()).collect()
    }
}

/// D-155: with work in hand Chef leaves its session only with the user's yes, and asks
/// once.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_during_work_waits_for_the_users_yes() {
    let r = rig(settings(600, 600));
    r.fake
        .push((0..6).map(|i| Turn::completed(format!("t{i}"))));
    assert_eq!(r.talks(1).await, "chef");
    r.ends("running");
    *r.room.lock().unwrap() = (Health::Green, 0.05);
    assert_eq!(r.talks(2).await, "chef");
    assert_eq!(r.talks(3).await, "chef");
    assert_eq!(
        r.open_questions(),
        [
            "Move Chef from claude · opus to claude · sonnet now, with work in hand?\n\
            claude-max has 5 % left. A new session reads the work again, which costs quota. \
            Until you answer, Chef stays on claude · opus."
        ]
    );
    *r.move_now.lock().unwrap() = Some(true);
    r.until_told("I move to claude · sonnet with my next step.")
        .await;
    assert_eq!(r.talks(4).await, "cheap");
    assert_eq!(r.open_questions(), Vec::<String>::new());
    r.chef.stop().await;
}

/// D-155: put off, Chef tells how the work ended on its own model and moves after that,
/// without asking again.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_yes_chef_moves_when_the_work_is_done() {
    let r = rig(settings(600, 600));
    r.fake
        .push((0..6).map(|i| Turn::completed(format!("t{i}"))));
    assert_eq!(r.talks(1).await, "chef");
    r.ends("running");
    *r.room.lock().unwrap() = (Health::Green, 0.05);
    *r.move_now.lock().unwrap() = Some(false);
    assert_eq!(r.talks(2).await, "chef");
    r.until_told("I change my model when this work is done.")
        .await;
    *r.home.lock().unwrap() = Some(4);
    r.ends("done");
    // The outcome was only noted, so Chef is asked to tell it: still the same work.
    let s = r.until("told", |s| s.turns == 4 && s.state == "idle");
    assert_eq!(s.await.agent.unwrap().name, "chef");
    assert_eq!(r.talks(5).await, "cheap");
    assert_eq!(r.questions.lock().unwrap().len(), 1);
    r.chef.stop().await;
}

/// D-155: a choice on the screen asks at once, also a second time, and a question nobody
/// needs any more goes away.
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_on_the_screen_asks_at_once() {
    let r = rig(settings(600, 600));
    r.fake
        .push((0..6).map(|i| Turn::completed(format!("t{i}"))));
    assert_eq!(r.talks(1).await, "chef");
    r.ends("running");
    let home = r.agent.lock().unwrap().clone();
    *r.agent.lock().unwrap() = chef_agent("gpt", "chatgpt");
    r.chef.recheck().await;
    r.chef.status().await;
    assert_eq!(r.open_questions().len(), 1);
    *r.agent.lock().unwrap() = home;
    r.chef.recheck().await;
    r.chef.status().await;
    assert_eq!(r.open_questions(), Vec::<String>::new());
    *r.agent.lock().unwrap() = chef_agent("gpt", "chatgpt");
    r.chef.recheck().await;
    r.chef.status().await;
    *r.move_now.lock().unwrap() = Some(false);
    r.until_told("I change my model when this work is done.")
        .await;
    r.chef.recheck().await;
    r.chef.status().await;
    assert_eq!(r.open_questions().len(), 1, "chosen again: asked again");
    assert_eq!(r.chef.status().await.turns, 1, "no turn for any of it");
    r.chef.stop().await;
}

/// D-155: a pool that runs out moves Chef during work without a yes, and takes the
/// question back.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_pool_does_not_wait_for_a_yes() {
    let r = rig(settings(600, 600));
    r.fake
        .push((0..6).map(|i| Turn::completed(format!("t{i}"))));
    assert_eq!(r.talks(1).await, "chef");
    r.ends("running");
    *r.room.lock().unwrap() = (Health::Green, 0.05);
    assert_eq!(r.talks(2).await, "chef");
    assert_eq!(r.open_questions().len(), 1);
    *r.heir.lock().unwrap() = Ok(chef_agent("gem", "gemini"));
    *r.empty.lock().unwrap() = Some("claude-max".into());
    assert_eq!(r.talks(3).await, "gem");
    assert_eq!(r.open_questions(), Vec::<String>::new());
    r.chef.stop().await;
}

/// D-062: with every pool empty Chef waits, says so once, and keeps the message.
#[tokio::test(flavor = "multi_thread")]
async fn with_no_agent_left_chef_waits_and_says_so() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("first")]);
    let said = |text: &str| crate::chat::Said {
        id: 41,
        conversation: 9,
        folder: "/p".into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said("hello")).await;
    r.until("first turn", |s| s.turns == 1).await;
    *r.empty.lock().unwrap() = Some("claude-max".into());
    r.chef.said(said("are you there?")).await;
    r.chef.said(said("hello?")).await;
    let s = r.until("waiting", |s| s.state.starts_with("waiting")).await;
    assert_eq!(s.turns, 1, "no turn on an empty pool");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let told = r.told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "said once: {told:?}");
    assert!(told[0].1.starts_with("No agent has quota"), "{told:?}");
    r.chef.stop().await;
}

/// R7.O3: a message whose turn fails is not lost; the next turn has it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_turn_keeps_the_users_message() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn {
            fail: Some(openchef_runtime::Failure::new(
                openchef_runtime::FailureKind::Crashed,
                "boom",
            )),
            ..Turn::default()
        },
        Turn::completed("answered"),
    ]);
    r.chef
        .said(crate::chat::Said {
            id: 41,
            conversation: 5,
            folder: "/p/app".into(),
            text: "fix the login".into(),
            choices: crate::chat::Choices::default(),
            name: None,
        })
        .await;
    r.until("answered after the failure", |s| {
        s.note.as_deref() == Some("answered")
    })
    .await;
    let with_message = r
        .fake
        .turns()
        .iter()
        .filter(|t| t.contains("fix the login"))
        .count();
    assert_eq!(with_message, 2, "the failed turn's message came again");
    r.chef.stop().await;
}

/// #206: Chef's own turns reach quota tracking on its pool: the stream's quota
/// signals, a turn's cost and a quota failure.
#[tokio::test(flavor = "multi_thread")]
async fn chefs_own_turns_reach_quota_tracking() {
    use openchef_runtime::{EventBody, Failure, FailureKind, QuotaSignal};
    let r = rig(settings(60, 60));
    let signal = QuotaSignal {
        windows: Vec::new(),
        exhausted: false,
    };
    r.fake.push([
        Turn {
            events: vec![EventBody::Quota(signal.clone())],
            usage: Usage {
                cost_usd: Some(0.25),
                ..Usage::default()
            },
            ..Turn::completed("one")
        },
        Turn {
            fail: Some(Failure::new(FailureKind::RateLimited, "slow down")),
            ..Turn::default()
        },
    ]);
    let said = |text: &str| crate::chat::Said {
        id: 41,
        conversation: 2,
        folder: "/p".into(),
        text: text.into(),
        choices: crate::chat::Choices::default(),
        name: None,
    };
    r.chef.said(said("hi")).await;
    r.until("first turn", |s| s.turns == 1).await;
    r.chef.said(said("again")).await;
    r.until("second turn", |s| s.turns >= 2).await;
    let metered = r.metered.lock().unwrap().clone();
    assert!(metered.len() >= 3, "{metered:?}");
    assert!(
        metered.iter().all(|(pool, _)| pool == "claude-max"),
        "{metered:?}"
    );
    assert_eq!(metered[0].1, EventBody::Quota(signal));
    assert!(
        matches!(&metered[1].1, EventBody::TurnCompleted(t) if t.usage.cost_usd == Some(0.25)),
        "{metered:?}"
    );
    assert!(
        matches!(&metered[2].1, EventBody::TurnFailed(f) if f.kind == FailureKind::RateLimited),
        "{metered:?}"
    );
    r.chef.stop().await;
}

/// R7.O1: what the user says starts a turn on its own, comes before the digest and
/// is the first reason; a message said while Chef is busy waits for the next turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_message_starts_a_turn_and_comes_first() {
    let r = rig(settings(60, 60));
    r.fake
        .push([Turn::completed("on it"), Turn::completed("and that")]);
    r.publish(EventKind::Stagnated, None);
    r.chef
        .said(crate::chat::Said {
            id: 41,
            conversation: 3,
            folder: "/p/app".into(),
            text: "add a dark mode".into(),
            choices: crate::chat::Choices::default(),
            name: None,
        })
        .await;
    r.until("the message handled", |s| {
        s.state == "idle" && r.fake.turns().iter().any(|t| t.contains("add a dark mode"))
    })
    .await;
    let sent = r.fake.turns();
    let turn = sent.iter().find(|t| t.contains("add a dark mode")).unwrap();
    let (before, _) = turn.split_once("DIGEST").unwrap();
    assert!(
        before.contains(
            "--- conversation 3 (/p/app), message 41\n[this conversation has no name yet: pass name with your say]\nadd a dark mode"
        ),
        "the message comes before the digest: {turn}"
    );
    let whys = r.whys.lock().unwrap().clone();
    let why = whys
        .iter()
        .find(|w| w.iter().any(|x| x.starts_with("user message")))
        .unwrap();
    assert_eq!(why[0], "user message in conversation 3", "{why:?}");
    r.chef.stop().await;
}

/// Past 70 % of the context Chef writes a summary; the next session starts from it.
#[tokio::test(flavor = "multi_thread")]
async fn rotation_carries_the_summary() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn {
            text: "busy".into(),
            usage: Usage {
                input_tokens: ROTATE_AT,
                ..Usage::default()
            },
            ..Turn::default()
        },
        Turn::completed("SUMMARY: task x loops on tests"),
        Turn::completed("fresh"),
    ]);
    r.publish(EventKind::Stagnated, None);
    r.until("rotated", |s| s.rotations == 1 && s.state == "idle")
        .await;
    r.publish(EventKind::Stagnated, None);
    let s = r
        .until("next turn", |s| s.turns == 2 && s.state == "idle")
        .await;
    assert_eq!(s.note.as_deref(), Some("fresh"));
    let sent = r.fake.turns();
    assert!(sent[1].contains("state summary"), "{}", sent[1]);
    assert!(
        sent[2].starts_with(super::SYSTEM) && sent[2].contains("task x loops on tests"),
        "a new session starts from the summary: {}",
        sent[2]
    );
    r.chef.stop().await;
}

/// R7.C1b: Chef tells the router its pool when it opens a session.
#[tokio::test(flavor = "multi_thread")]
async fn chef_reports_its_pool() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("ok")]);
    assert!(r.pools.lock().unwrap().is_empty(), "no session, no reserve");
    r.publish(EventKind::Stagnated, None);
    r.until("one turn", |s| s.turns == 1).await;
    assert_eq!(*r.pools.lock().unwrap(), [Some("claude-max".to_owned())]);
    r.chef.stop().await;
}

/// R7.C1b economy ladder: a yellow pool slows the heartbeat down, a pool at the
/// reserve stops it (triggers only), and recovery brings it back.
#[tokio::test(flavor = "multi_thread")]
async fn economy_ladder_slows_then_stops_the_heartbeat() {
    let r = rig(settings(1, 600));
    r.fake
        .push((0..40).map(|i| Turn::completed(format!("note {i}"))));
    r.publish(EventKind::AttemptStarted, Some(7));
    r.until("a first heartbeat", |s| s.turns >= 1).await;
    let beats = || {
        r.whys
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .filter(|w| *w == "heartbeat")
            .count()
    };

    *r.room.lock().unwrap() = (Health::Yellow, 0.5);
    r.until("slow heartbeat", |s| {
        s.economy == Economy::SlowHeartbeat && s.state == "idle"
    })
    .await;
    let before = beats();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let slow = beats() - before;
    assert!(slow <= 2, "at most one per 3 s, not one per second: {slow}");
    let wire = super::to_wire(r.chef.status().await);
    assert_eq!(wire.economy.as_deref(), Some("slow heartbeat"));

    *r.room.lock().unwrap() = (Health::Green, 0.10);
    r.until("lower effort", |s| {
        s.economy == Economy::LowerEffort && s.state == "idle"
    })
    .await;
    let before = beats();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(beats(), before, "no heartbeat at the reserve");

    *r.room.lock().unwrap() = (Health::Green, 0.9);
    r.until("the ladder unwinds", |s| s.economy == Economy::Normal)
        .await;
    let back = beats();
    r.until("heartbeat again", |_| beats() > back).await;
    r.chef.stop().await;
}

/// R7.C1b: once the router picks another agent for Chef (its home agent after a
/// reset) and that pool is above the reserve, Chef writes its summary and the next
/// session starts from it on that agent; below the reserve it stays where it is.
#[tokio::test(flavor = "multi_thread")]
async fn chef_returns_home_with_its_summary() {
    let r = rig(settings(60, 60));
    *r.agent.lock().unwrap() = chef_agent("away", "chatgpt");
    r.fake.push([
        Turn::completed("first"),
        Turn::completed("second"),
        Turn::completed("SUMMARY: task x waits for its review"),
        Turn::completed("home again"),
    ]);
    r.publish(EventKind::Stagnated, None);
    r.until("on the way", |s| s.turns == 1 && s.state == "idle")
        .await;

    *r.agent.lock().unwrap() = chef_agent("home", "claude-max");
    *r.room.lock().unwrap() = (Health::Green, 0.10);
    r.publish(EventKind::Stagnated, None);
    let s = r
        .until("stays away", |s| s.turns == 2 && s.state == "idle")
        .await;
    assert_eq!(
        s.agent.unwrap().name,
        "away",
        "home is still at the reserve"
    );

    *r.room.lock().unwrap() = (Health::Green, 0.9);
    r.publish(EventKind::Stagnated, None);
    let s = r.until("home", |s| s.turns == 3 && s.state == "idle").await;
    assert_eq!(s.agent.unwrap().name, "home");
    assert_eq!(s.note.as_deref(), Some("home again"));
    let sent = r.fake.turns();
    assert!(
        !sent[1].starts_with(super::SYSTEM),
        "same session: {}",
        sent[1]
    );
    assert_eq!(sent[2], SUMMARY_PROMPT);
    assert!(
        sent[3].starts_with(super::SYSTEM) && sent[3].contains("task x waits for its review"),
        "the home session starts from the summary: {}",
        sent[3]
    );
    assert_eq!(
        *r.pools.lock().unwrap(),
        [Some("chatgpt".to_owned()), Some("claude-max".to_owned())]
    );
    r.chef.stop().await;
}

/// `chef/set`: the user's choice takes effect at Chef's next turn, without waiting
/// for the next periodic check of where Chef should work.
#[tokio::test(flavor = "multi_thread")]
async fn a_recheck_moves_chef_at_its_next_turn() {
    let r = rig(Settings {
        recheck: Duration::from_secs(3600),
        ..settings(60, 60)
    });
    r.fake.push([
        Turn::completed("first"),
        Turn::completed("second"),
        Turn::completed("third"),
        Turn::completed("SUMMARY: nothing waits"),
        Turn::completed("on codex now"),
    ]);
    for turns in [1, 2] {
        r.publish(EventKind::Stagnated, None);
        r.until("on chef", |s| s.turns == turns && s.state == "idle")
            .await;
    }

    *r.agent.lock().unwrap() = chef_agent("gpt", "chatgpt");
    r.publish(EventKind::Stagnated, None);
    let s = r
        .until("third", |s| s.turns == 3 && s.state == "idle")
        .await;
    assert_eq!(s.agent.unwrap().name, "chef", "no check before the hour");

    r.chef.recheck().await;
    r.publish(EventKind::Stagnated, None);
    let s = r
        .until("moved", |s| s.turns == 4 && s.state == "idle")
        .await;
    assert_eq!(s.agent.unwrap().name, "gpt");
    assert_eq!(s.note.as_deref(), Some("on codex now"));
    r.chef.stop().await;
}

/// A digest names its triggers and each task's step, time and last tools; never raw
/// output.
#[test]
fn digest_is_compact() {
    let now = time::OffsetDateTime::UNIX_EPOCH + Duration::from_secs(600);
    let t = crate::policy::tests::test_task(
        std::path::Path::new("/w"),
        openchef_core::PermissionMode::Manual,
    );
    let step = openchef_core::Step {
        task_id: t.id.clone(),
        index: 1,
        title: "Add login".into(),
        prompt: "a very long prompt".into(),
        files: Vec::new(),
        builds_on: Vec::new(),
        cli: None,
        verify: None,
        importance: openchef_core::Importance::Normal,
        status: openchef_core::StepStatus::Running,
        retries: 0,
        verified_commit: None,
        updated_at: now,
    };
    let d = openchef_engine::service::Detail {
        task: t.clone(),
        steps: vec![step],
        attempts: Vec::new(),
        findings: Vec::new(),
        debate_turns: (2, 12),
        driving: true,
        chef: Vec::new(),
    };
    let view = super::task_view(&d, &["Bash:cargo test".into()], None, now);
    assert_eq!(view["step"], "1/1 Add login");
    assert_eq!(view["elapsed_min"], 10);
    // #684: whose work it is, beyond a step title that two tasks can share.
    assert_eq!(view["project"], t.repo_root.display().to_string());
    assert_eq!(view["request"], t.prompt.as_str());
    assert_eq!(view["last_tools"][0], "Bash:cargo test");
    let text = super::digest(&["stall: x".into()], false, &[view], &[], &[]);
    assert!(text.starts_with("Digest — stall: x\n"), "{text}");
    assert!(text.contains(t.id.as_str()) && !text.contains("a very long prompt"));
    assert!(!text.contains("away"), "{text}");
    let away = super::digest(&["stall: x".into()], true, &[], &[], &[]);
    assert!(
        away.contains("The user is away. Ask them nothing"),
        "{away}"
    );
}

fn action(tool: &str, message: &str) -> openchef_store::ChefActionRow {
    openchef_store::ChefActionRow {
        at: time::OffsetDateTime::UNIX_EPOCH,
        agent: "opus".into(),
        tool: tool.into(),
        message: message.into(),
    }
}

/// A refused call is recorded too, and does not make the user's task Chef's own (#246).
#[test]
fn a_refused_start_makes_no_task_chefs() {
    use super::hands::started_by_chef;
    assert!(!started_by_chef(&[action("start_task", "refused: x")]));
    assert!(started_by_chef(&[action("start_task", "why")]));
}

/// A pipeline of one running step.
fn one_step(now: time::OffsetDateTime) -> openchef_engine::service::Detail {
    let mut t = crate::policy::tests::test_task(
        std::path::Path::new("/w"),
        openchef_core::PermissionMode::Manual,
    );
    t.kind = openchef_core::Kind::Pipeline;
    t.status = openchef_core::TaskStatus::Running;
    let step = openchef_core::Step {
        task_id: t.id.clone(),
        index: 1,
        title: "s".into(),
        prompt: "p".into(),
        files: Vec::new(),
        builds_on: Vec::new(),
        cli: None,
        verify: None,
        importance: openchef_core::Importance::Normal,
        status: openchef_core::StepStatus::Running,
        retries: 0,
        verified_commit: None,
        updated_at: now,
    };
    openchef_engine::service::Detail {
        task: t,
        steps: vec![step],
        attempts: Vec::new(),
        findings: Vec::new(),
        debate_turns: (0, 0),
        driving: false,
        chef: Vec::new(),
    }
}

/// #312: the view says who let a plan run and where a done task was merged.
#[test]
fn task_view_names_the_plan_approver_and_the_merge() {
    let now = time::OffsetDateTime::now_utc();
    let mut d = one_step(now);
    let by = |d: &openchef_engine::service::Detail| {
        super::task_view(d, &[], None, now)["plan_approved_by"].clone()
    };
    assert_eq!(by(&d), "auto");
    d.chef.push(action("approve_plan", "refused: no consent"));
    assert_eq!(by(&d), "auto", "a refused call did nothing");
    d.chef.push(action("approve_plan", "ok"));
    assert_eq!(by(&d), "chef");
    d.task.plan_approved_by_user = true;
    assert_eq!(by(&d), "user");
    d.task.status = openchef_core::TaskStatus::AwaitingApproval;
    assert_eq!(by(&d), serde_json::Value::Null, "not approved yet");
    let view = super::task_view(&d, &[], Some("main"), now);
    assert_eq!(view["merged_into"], "main");
    // D-157: only a done git task that is not merged yet names where it lands.
    let mut done = d.clone();
    done.task.status = openchef_core::TaskStatus::Done;
    done.task.workspace = openchef_core::Workspace::Git;
    done.task.base_branch = Some("work".into());
    let lands = |merged| super::task_view(&done, &[], merged, now)["lands_on"].clone();
    assert_eq!(lands(None), "work");
    assert_eq!(lands(Some("work")), serde_json::Value::Null);
    assert_eq!(
        view["unchecked_steps"],
        serde_json::json!([]),
        "still running"
    );
    d.steps[0].status = openchef_core::StepStatus::Verified;
    let view = super::task_view(&d, &[], None, now);
    assert_eq!(
        view["unchecked_steps"],
        serde_json::json!([1]),
        "done, nothing checked it"
    );
    d.steps[0].verify = Some("make test".into());
    let view = super::task_view(&d, &[], None, now);
    assert_eq!(
        view["unchecked_steps"],
        serde_json::json!([]),
        "its command checked it"
    );
    // Live test 2026-12-08: a deferred request shows on its own task only.
    let away = |task: &openchef_core::TaskId| openchef_core::Approval {
        id: 9,
        task_id: Some(task.clone()),
        conversation: None,
        agent: "opus".into(),
        kind: openchef_core::ApprovalKind::Command,
        status: openchef_core::ApprovalStatus::Deferred,
        tool: Some("Bash".into()),
        summary: "Bash: curl -sS https://example.com".into(),
        options: Vec::new(),
        answer: None,
        decided_by: None,
        chef: false,
        resumed: false,
        created_at: now,
        expires_at: now,
        decided_at: Some(now),
        held_until: None,
        about: None,
        runs: None,
        purpose: None,
    };
    let mut view = super::task_view(&d, &[], None, now);
    super::add_deferred(
        &mut view,
        &[away(&openchef_core::TaskId::generate().unwrap())],
    );
    assert!(view.get("deferred_requests").is_none(), "{view}");
    super::add_deferred(&mut view, &[away(&d.task.id)]);
    assert_eq!(
        view["deferred_requests"],
        serde_json::json!(["9 command: Bash: curl -sS https://example.com"])
    );
}

/// Seen live: a step wrote nothing and its check passed on the old code; Chef sees which.
#[test]
fn task_view_names_the_steps_that_changed_no_file() {
    let now = time::OffsetDateTime::UNIX_EPOCH;
    let task = crate::policy::tests::test_task(
        std::path::Path::new("/w"),
        openchef_core::PermissionMode::Manual,
    );
    let attempt = |step_index: u32, outcome: &str| openchef_core::Attempt {
        id: i64::from(step_index),
        task_id: task.id.clone(),
        step_index,
        role: openchef_core::AttemptRole::Implement,
        agent: "gpt".into(),
        runtime: "codex".into(),
        model: String::new(),
        pool: "chatgpt".into(),
        status: openchef_core::AttemptStatus::Succeeded,
        outcome: Some(outcome.into()),
        started_at: now,
        ended_at: Some(now),
    };
    let d = openchef_engine::service::Detail {
        attempts: vec![
            attempt(1, "verified"),
            attempt(2, "verified; changed no file"),
        ],
        task: task.clone(),
        steps: Vec::new(),
        findings: Vec::new(),
        debate_turns: (0, 0),
        driving: false,
        chef: Vec::new(),
    };
    let view = super::task_view(&d, &[], None, now);
    assert_eq!(view["unchanged_steps"], serde_json::json!([2]));
}

/// Live test 2026-12-08: Chef reads what each step's agent said, cut to the given
/// length; steps without an answer are left out, and no answer adds no field.
#[test]
fn add_answers_carries_each_steps_final_answer() {
    use openchef_engine::service::{Report, StepAnswer, StepLine};
    let step = |index: u32, answer: Option<&str>| StepLine {
        index,
        title: format!("s{index}"),
        status: openchef_core::StepStatus::Verified,
        verify: None,
        verification: None,
        commit: None,
        answer: answer.map(|t| StepAnswer {
            agent: "opus".into(),
            text: t.into(),
        }),
    };
    let mut report: Report = serde_json::from_value(serde_json::json!({
        "task": "kcgb9d2tv7",
        "title": "t",
        "status": "done",
    }))
    .unwrap();
    let mut view = serde_json::json!({ "task": "kcgb9d2tv7" });
    super::add_answers(&mut view, &report, 10);
    assert!(view.get("agent_said").is_none(), "{view}");
    report.steps = vec![step(1, None), step(2, Some("the write did not work"))];
    super::add_answers(&mut view, &report, 10);
    assert_eq!(
        view["agent_said"],
        serde_json::json!([{ "step": 2, "agent": "opus", "text": "the write…" }])
    );
}

/// Live test 2026-12-08: after a task ends, `task_status` shows Chef what the step's
/// agent said, so Chef can relay the answer the user asked for.
#[tokio::test(flavor = "multi_thread")]
async fn task_status_shows_what_the_agent_said() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let (s, fake) = service(dir.path()).await;
    fake.push([Turn::completed(
        "The write outside the workspace did not work.",
    )]);
    let task = s
        .run(openchef_engine::service::RunRequest {
            prompt: "try a write outside".into(),
            dir: folder,
            ..openchef_engine::service::RunRequest::default()
        })
        .await
        .unwrap();
    for _ in 0..500 {
        if s.get(&task.id).await.unwrap().task.status == openchef_core::TaskStatus::Done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let hands = super::Hands {
        chef: rig(settings(60, 60)).chef.clone(),
        service: Arc::new(std::sync::OnceLock::from(s.clone())),
        notify: None,
        agents: vec!["opus".into()],
        catalog: None,
        chat: None,
        config_file: None,
        away: None,
        finder: None,
        copies: None,
        memory: None,
        failures: crate::clis::Failures::default(),
    };
    let out = hands
        .act(
            "task_status",
            serde_json::json!({ "task": task.id.as_str() }),
        )
        .await;
    assert!(!out.refused, "{out:?}");
    let view: serde_json::Value = serde_json::from_str(&out.text).unwrap();
    assert_eq!(view["status"], "done", "{view}");
    assert_eq!(
        view["changed_nothing"], true,
        "a folder task that only looked: {view}"
    );
    assert_eq!(
        view["agent_said"],
        serde_json::json!([{
            "step": 1,
            "agent": "claude",
            "text": "The write outside the workspace did not work."
        }])
    );
}

/// A service over a fake agent whose turns hang, so a task stays running.
pub(crate) async fn service(
    dir: &std::path::Path,
) -> (openchef_engine::service::Service, FakeRuntime) {
    service_with(dir, |_| {}).await
}

/// [`service`] with its parts changed by `adjust` before it starts.
pub(crate) async fn service_with(
    dir: &std::path::Path,
    adjust: impl FnOnce(&mut openchef_engine::service::Deps),
) -> (openchef_engine::service::Service, FakeRuntime) {
    let store = openchef_store::Store::open(&dir.join("state.db"))
        .await
        .unwrap();
    let fake = FakeRuntime::new("claude", []);
    let mut runtimes: Runtimes = std::collections::HashMap::new();
    runtimes.insert(
        "claude".into(),
        Arc::new(fake.clone()) as Arc<dyn DynRuntime>,
    );
    let router = Arc::new(openchef_engine::Ordered {
        agents: vec![Agent {
            name: "opus".into(),
            runtime: "claude".into(),
            model: None,
            pool: "claude-max".into(),
            effort: None,
        }],
        cooldown: None,
    });
    let spec_dir = dir.to_path_buf();
    let spec_for: openchef_engine::SpecFor = Arc::new(move |_, _, _, _, _| {
        Ok(SessionSpec {
            dir: spec_dir.clone(),
            model: None,
            effort: None,
            mode: openchef_core::PermissionMode::Manual,
            deny_rules: Vec::new(),
            ask_rules: Vec::new(),
            web_access: false,
            own_setup: None,
            env: Vec::new(),
            approver: Arc::new(NoTools),
            ask_user: None,
            log_path: None,
            on_spawn: None,
            confine: None,
            read_dirs: Vec::new(),
        })
    });
    let cfg = openchef_engine::Config::new(store, runtimes, router, spec_for, &dir.join("home"));
    let mut deps = openchef_engine::service::Deps {
        engine: cfg,
        event_dir: dir.join("events"),
        default_permissions: None,
        on_fail: None,
        approval_timeout: None,
        chef_window: Some(Duration::from_secs(2)),
        notify: None,
        tap: None,
        sandbox_check: None,
    };
    adjust(&mut deps);
    let s = openchef_engine::service::Service::new(deps).unwrap();
    s.start().await.unwrap();
    (s, fake)
}

/// A running folder task, Chef's hands on its service, and helpers to raise
/// requests.
struct Desk {
    dir: tempfile::TempDir,
    s: openchef_engine::service::Service,
    task: openchef_core::Task,
    hands: super::Hands,
    rig: Rig,
    fake: FakeRuntime,
}

impl Desk {
    async fn open() -> Self {
        Self::open_with(|_| {}).await
    }

    /// [`Desk::open`] with the service's parts changed by `adjust`.
    async fn open_with(adjust: impl FnOnce(&mut openchef_engine::service::Deps)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("work");
        std::fs::create_dir_all(&folder).unwrap();
        let mut memory = None;
        let (s, fake) = service_with(dir.path(), |deps| {
            let store = deps.engine.store.clone();
            memory = Some(crate::memory::tests::memory(store));
            adjust(deps);
        })
        .await;
        fake.push([Turn {
            hang: true,
            ..Turn::default()
        }]);
        let task = s
            .run(openchef_engine::service::RunRequest {
                prompt: "do it".into(),
                dir: folder,
                ..openchef_engine::service::RunRequest::default()
            })
            .await
            .unwrap();
        let rig = rig(settings(60, 60));
        let hands = super::Hands {
            chef: rig.chef.clone(),
            service: Arc::new(std::sync::OnceLock::from(s.clone())),
            notify: None,
            agents: vec!["opus".into(), "gpt".into()],
            catalog: None,
            chat: Some(crate::chat::Chat::new(s.clone())),
            config_file: None,
            away: None,
            finder: Some(Arc::new(crate::projects::Finder::new(s.clone(), &[]))),
            copies: Some(Arc::new(super::Copies::new(
                dir.path().join("shadow"),
                None,
            ))),
            memory,
            failures: crate::clis::Failures::default(),
        };
        Self {
            dir,
            s,
            task,
            hands,
            rig,
            fake,
        }
    }

    /// Raises a request as an agent would; it resolves when someone decides.
    async fn ask(
        &self,
        kind: openchef_core::ApprovalKind,
        chef: bool,
    ) -> (i64, tokio::task::JoinHandle<openchef_core::Approval>) {
        let (s, req) = (
            self.s.clone(),
            openchef_engine::service::AskRequest {
                task: Some(self.task.id.clone()),
                conversation: None,
                agent: "opus".into(),
                kind,
                tool: Some("Bash".into()),
                summary: "cargo test".into(),
                options: Vec::new(),
                raw: None,
                chef,
                undecided: None,
            },
        );
        let asked =
            tokio::spawn(async move { s.ask(req, &CancellationToken::new()).await.unwrap() });
        let f = openchef_store::ApprovalFilter {
            pending: true,
            ..openchef_store::ApprovalFilter::default()
        };
        for _ in 0..500 {
            if let Some(a) = self.s.approvals(f.clone()).await.unwrap().last() {
                return (a.id, asked);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no pending request");
    }

    async fn step_titles(&self, id: &TaskId) -> Vec<String> {
        let steps = self.s.get(id).await.unwrap().steps;
        steps.into_iter().map(|s| s.title).collect()
    }

    /// A pipeline task in another folder, awaiting approval of `steps`.
    async fn planned(&self, steps: Vec<serde_json::Value>) -> TaskId {
        let plan = serde_json::json!({"title": "Build it", "steps": steps});
        self.fake.push([Turn::completed(format!(
            "```json
{plan}
```"
        ))]);
        // Another folder: the Desk's own task is working in its folder.
        let folder = self.dir.path().join("plans");
        std::fs::create_dir_all(&folder).unwrap();
        let request = openchef_engine::service::RunRequest {
            prompt: "plan it".into(),
            dir: folder,
            ..openchef_engine::service::RunRequest::default()
        };
        let id = self.s.pipeline(request, false).await.unwrap().id;
        for _ in 0..500 {
            let t = self.s.get(&id).await.unwrap().task;
            if t.status == openchef_core::TaskStatus::AwaitingApproval {
                return id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the plan never waited for approval");
    }

    /// Chef's actions recorded on the task, as `tool: message`.
    /// The task's running attempt, once it has one.
    async fn running_attempt(&self) -> i64 {
        for _ in 0..500 {
            let running = self
                .s
                .get(&self.task.id)
                .await
                .unwrap()
                .attempts
                .iter()
                .find(|a| a.status == openchef_core::AttemptStatus::Running)
                .map(|a| a.id);
            if let Some(a) = running {
                return a;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no running attempt");
    }

    /// Records Chef's `start_task` for the desk's task: it becomes Chef's (#246).
    async fn chef_started(&self) {
        self.s
            .chef_action(
                &self.task.id,
                "opus",
                "start_task",
                "for conversation 1: test",
            )
            .await
            .unwrap();
    }

    async fn actions(&self) -> Vec<String> {
        let (past, sub) = self.s.watch(&self.task.id, true).await.unwrap();
        self.s.unwatch(&sub);
        past.iter()
            .filter(|e| e.kind == EventKind::ChefAction)
            .map(|e| {
                format!(
                    "{}: {}",
                    e.status.clone().unwrap_or_default(),
                    e.message.clone().unwrap_or_default()
                )
            })
            .collect()
    }

    async fn close(self) {
        self.rig.chef.stop().await;
        self.s.stop(Duration::from_secs(10)).await.unwrap();
    }
}

/// D-094 (was #246): Chef stands in for the user, so it also refuses a request on a
/// task the user started. The digest tells Chef who started the task, Chef still
/// cancels only its own tasks, and `start_task` refuses an agent that is not
/// configured, naming the ones that are.
#[tokio::test(flavor = "multi_thread")]
async fn chef_decides_the_users_own_task_but_cancels_only_its_own() {
    use openchef_core::{ApprovalKind, ApprovalStatus, DecidedBy};
    use serde_json::json;
    let d = Desk::open().await;
    let (id, asked) = d.ask(ApprovalKind::Command, true).await;
    let deny = d
        .hands
        .act("deny", json!({"request": id, "reason": "unexplained"}))
        .await;
    assert!(!deny.refused, "{deny:?}");
    let got = asked.await.unwrap();
    assert_eq!(
        (got.status, got.decided_by),
        (ApprovalStatus::Denied, Some(DecidedBy::Chef))
    );
    let detail = d.s.get(&d.task.id).await.unwrap();
    let view = super::task_view(&detail, &[], None, time::OffsetDateTime::now_utc());
    assert_eq!(view["started_by"], "user");
    assert_eq!(view["workspace"], "folder", "#313: Chef sees a folder task");
    let (conv, _) = d.s.user_said(&d.task.repo_root, None, "x").await.unwrap();
    let ghost = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv.id, "kind": "run", "prompt": "x", "agent": "claude", "reason": "r"}),
        )
        .await;
    assert!(
        ghost.refused
            && ghost
                .text
                .contains("\"claude\" is not configured; use one of: opus, gpt"),
        "{ghost:?}"
    );
    let task = d.task.id.to_string();
    let users = d
        .hands
        .act("cancel", json!({"task": task, "reason": "loops"}))
        .await;
    assert!(
        users.refused && users.text.contains("started by the user"),
        "{users:?}"
    );
    d.chef_started().await;
    let cancelled = d
        .hands
        .act("cancel", json!({"task": task, "reason": "loops"}))
        .await;
    assert!(!cancelled.refused, "{cancelled:?}");
    let t = d.s.get(&d.task.id).await.unwrap().task;
    assert_eq!(
        t.reason.as_deref(),
        Some("cancelled by Chef: loops"),
        "a Chef cancel is not the user's"
    );
    d.close().await;
}

/// D-046: Chef settles a permission request only with a reason, records it as
/// Chef's decision, and leaves questions to the user.
#[tokio::test(flavor = "multi_thread")]
async fn chef_approves_with_a_reason_never_questions() {
    use openchef_core::{ApprovalKind, ApprovalStatus, DecidedBy};
    use serde_json::json;
    let d = Desk::open().await;
    let (id, asked) = d.ask(ApprovalKind::Command, true).await;
    let no_reason = d.hands.act("approve", json!({"request": id})).await;
    assert!(
        no_reason.refused && no_reason.text.contains("reason"),
        "{no_reason:?}"
    );
    let done = d
        .hands
        .act(
            "approve",
            json!({"request": id, "reason": "tests are routine"}),
        )
        .await;
    assert!(!done.refused, "{done:?}");
    let got = asked.await.unwrap();
    assert_eq!(
        (got.status, got.decided_by),
        (ApprovalStatus::Allowed, Some(DecidedBy::Chef))
    );
    assert_eq!(got.answer.as_deref(), Some("Chef: tests are routine"));
    let again = d
        .hands
        .act("deny", json!({"request": id, "reason": "late"}))
        .await;
    assert!(
        again.refused && again.text.contains("not pending"),
        "{again:?}"
    );

    let (qid, question) = d.ask(ApprovalKind::Question, false).await;
    let refused = d
        .hands
        .act("approve", json!({"request": qid, "reason": "guess"}))
        .await;
    assert!(
        refused.refused && refused.text.contains("question"),
        "{refused:?}"
    );
    d.s.decide(qid, ApprovalStatus::Answered, Some("postgres".into()))
        .await
        .unwrap();
    question.await.unwrap();
    assert_eq!(
        d.actions().await,
        [format!("approve: request {id}: tests are routine")]
    );
    d.close().await;
}

/// A request not routed to Chef is the user's; one Chef leaves past its window is
/// handed to the user and Chef can no longer decide it.
#[tokio::test(flavor = "multi_thread")]
async fn chef_only_decides_its_own_requests_in_time() {
    use openchef_core::{ApprovalKind, ApprovalStatus};
    use serde_json::json;
    let d = Desk::open().await;
    let (users, theirs) = d.ask(ApprovalKind::Command, false).await;
    let refused = d
        .hands
        .act("approve", json!({"request": users, "reason": "looks fine"}))
        .await;
    assert!(
        refused.refused && refused.text.contains("user's"),
        "{refused:?}"
    );
    d.s.decide(users, ApprovalStatus::Denied, None)
        .await
        .unwrap();
    theirs.await.unwrap();

    let (late, waiting) = d.ask(ApprovalKind::Command, true).await;
    // Past Chef's 2 s window the request is handed to the user: wait for that, not
    // for a fixed time a loaded runner may overrun (#187).
    let open = openchef_store::ApprovalFilter {
        pending: true,
        ..openchef_store::ApprovalFilter::default()
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let now = d.s.approvals(open.clone()).await.unwrap();
        if now.iter().any(|a| a.id == late && !a.chef) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "handed to the user: {now:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let too_late = d
        .hands
        .act("approve", json!({"request": late, "reason": "fine"}))
        .await;
    assert!(too_late.refused, "{too_late:?}");
    d.s.decide(late, ApprovalStatus::Allowed, None)
        .await
        .unwrap();
    assert_eq!(waiting.await.unwrap().status, ApprovalStatus::Allowed);
    d.close().await;
}

/// D-068: the user may decide a request Chef is still deciding; their decision
/// wins, and Chef's later one is recorded as superseded, not refused.
#[tokio::test(flavor = "multi_thread")]
async fn the_users_decision_supersedes_chefs() {
    use openchef_core::{ApprovalKind, ApprovalStatus};
    use serde_json::json;
    let d = Desk::open().await;
    let (id, asked) = d.ask(ApprovalKind::Command, true).await;
    d.s.decide(id, ApprovalStatus::Denied, None).await.unwrap();
    assert_eq!(asked.await.unwrap().status, ApprovalStatus::Denied);
    let late = d
        .hands
        .act("approve", json!({"request": id, "reason": "routine"}))
        .await;
    assert!(
        !late.refused && late.text.contains("denied by the user"),
        "{late:?}"
    );
    assert_eq!(
        d.actions().await,
        [format!(
            "approve: request {id}: routine; superseded by the user"
        )]
    );
    d.close().await;
}

/// D-068: Chef hears at its next turn that the user overruled its "allow"; that
/// alone starts no turn.
#[tokio::test(flavor = "multi_thread")]
async fn an_overrule_reaches_chefs_next_digest() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("noted")]);
    let mut ev = Event::new(
        &r.task,
        time::OffsetDateTime::now_utc(),
        EventKind::ApprovalDecided,
    );
    ev.approval = Some(
        serde_json::from_value(serde_json::json!({
            "id": 9, "task": r.task.to_string(), "agent": "opus", "kind": "command",
            "status": "denied", "summary": "rm -rf build", "decided_by": "user",
            "answer": openchef_engine::service::OVERRULED, "chef": true,
            "created_at": "2026-12-06T00:00:00Z", "expires_at": "2026-12-06T01:00:00Z"
        }))
        .unwrap(),
    );
    ChefTap(r.chef.clone()).publish(ev);
    r.publish(EventKind::Stagnated, None);
    r.until("one turn", |s| s.turns == 1 && s.state == "idle")
        .await;
    let whys = r.whys.lock().unwrap().clone();
    assert_eq!(
        whys[0],
        [
            format!("breaker: task {} step 1 stagnated", r.task),
            format!(
                "the user overruled your allow of request 9: task {} rm -rf build",
                r.task
            ),
        ],
        "one digest, the overrule with the breaker: {whys:?}"
    );
    r.chef.stop().await;
}

/// No tool beyond Chef's list; plans are validated; `cancel` stops the task and is
/// recorded with its reason.
/// D-061: approving needs the user's yes said after Chef presented the task in the
/// same conversation; `auto_start` and `merge = ask` change who must agree.
#[tokio::test(flavor = "multi_thread")]
async fn consent_is_a_newer_user_message_in_the_same_conversation() {
    use serde_json::json;
    let d = Desk::open().await;
    let task = d.task.id.to_string();
    let folder = d.s.get(&d.task.id).await.unwrap().task.repo_root.clone();
    let approve = |consent: Option<i64>| json!({"task": task, "consent": consent, "reason": "the user agreed"});
    let (conv, early) = d.s.user_said(&folder, None, "go ahead").await.unwrap();
    let none = d.hands.act("approve_plan", approve(Some(early.id))).await;
    assert!(none.refused && none.text.contains("present"), "{none:?}");

    let shown =
        d.s.chef_said(conv.id, "the plan", vec![task.clone()])
            .await
            .unwrap();
    let older = d.hands.act("approve_plan", approve(Some(early.id))).await;
    assert!(
        older.refused && older.text.contains("does not answer"),
        "{older:?}"
    );
    let missing = d.hands.act("approve_plan", approve(None)).await;
    assert!(
        missing.refused && missing.text.contains("consent"),
        "{missing:?}"
    );
    let chefs = d.hands.act("approve_plan", approve(Some(shown.id))).await;
    assert!(
        chefs.refused && chefs.text.contains("not the user's"),
        "{chefs:?}"
    );
    let (_, elsewhere) = d.s.user_said(&folder, None, "yes").await.unwrap();
    let other = d
        .hands
        .act("approve_plan", approve(Some(elsewhere.id)))
        .await;
    assert!(
        other.refused && other.text.contains("does not answer"),
        "{other:?}"
    );

    // A valid yes passes the check; the service then refuses: the task is no plan.
    let (_, yes) =
        d.s.user_said(&folder, Some(conv.id), "yes, go")
            .await
            .unwrap();
    let passed = d.hands.act("approve_plan", approve(Some(yes.id))).await;
    assert!(
        passed.refused && !passed.text.contains("consent"),
        "{passed:?}"
    );
    // D-071: `config/reload` hands the actor new values; the next call follows them.
    d.rig
        .chef
        .configure(Settings {
            auto_start: true,
            ..settings(60, 60)
        })
        .await;
    let auto = d.hands.act("approve_plan", approve(None)).await;
    assert!(auto.refused && !auto.text.contains("consent"), "{auto:?}");

    let merge = |consent: Option<i64>| json!({"task": task, "consent": consent, "reason": "done"});
    let running = d.hands.act("merge_task", merge(None)).await;
    assert!(
        running.refused && running.text.contains("done"),
        "{running:?}"
    );
    d.rig
        .chef
        .configure(Settings {
            merge: openchef_config::MergePolicy::Ask,
            ..settings(60, 60)
        })
        .await;
    let ask = d.hands.act("merge_task", merge(None)).await;
    assert!(ask.refused && ask.text.contains("consent"), "{ask:?}");
    d.close().await;
}

/// D-061: a yes answers one presentation of one task and is spent by the action it
/// allowed. The plan's yes does not also merge, and a yes to another task's
/// presentation does not count for this one.
#[tokio::test(flavor = "multi_thread")]
async fn consent_is_spent_once_on_one_task() {
    use serde_json::json;
    let d = Desk::open().await;
    d.rig
        .chef
        .configure(Settings {
            merge: openchef_config::MergePolicy::Ask,
            ..settings(60, 60)
        })
        .await;
    let id = d.task.id.clone();
    let task = id.to_string();
    let folder = d.s.get(&id).await.unwrap().task.repo_root.clone();
    let merge = |consent: i64| json!({"task": task, "consent": consent, "reason": "done"});
    let (conv, _) = d.s.user_said(&folder, None, "hi").await.unwrap();
    d.s.chef_said(conv.id, "the plan", vec![task.clone()])
        .await
        .unwrap();
    let (_, plan_yes) =
        d.s.user_said(&folder, Some(conv.id), "yes, go")
            .await
            .unwrap();
    // What approve_plan records when it spends that yes.
    let yes = super::consent(&d.s, &id, Some(plan_yes.id)).await.unwrap();
    d.s.chef_action(&id, "chef", "approve_plan", &format!("agreed; {yes}"))
        .await
        .unwrap();

    let reused = d.hands.act("merge_task", merge(plan_yes.id)).await;
    assert!(
        reused.refused && reused.text.contains("already used"),
        "{reused:?}"
    );
    // A later user message is no yes to a merge Chef never presented.
    let (_, chatter) =
        d.s.user_said(&folder, Some(conv.id), "how is it going?")
            .await
            .unwrap();
    let unasked = d.hands.act("merge_task", merge(chatter.id)).await;
    assert!(
        unasked.refused && unasked.text.contains("already used"),
        "{unasked:?}"
    );

    // A yes that answers another task's presentation is not this task's.
    d.s.chef_said(conv.id, "the result, merge?", vec![task.clone()])
        .await
        .unwrap();
    d.s.chef_said(conv.id, "another plan", vec!["t-other".into()])
        .await
        .unwrap();
    let (_, other_yes) = d.s.user_said(&folder, Some(conv.id), "yes").await.unwrap();
    let crossed = d.hands.act("merge_task", merge(other_yes.id)).await;
    assert!(
        crossed.refused && crossed.text.contains("another presentation"),
        "{crossed:?}"
    );

    // Presented anew and agreed anew: the consent passes; the service then refuses
    // because the task is not done.
    d.s.chef_said(conv.id, "the result, merge?", vec![task.clone()])
        .await
        .unwrap();
    let (_, merge_yes) =
        d.s.user_said(&folder, Some(conv.id), "merge it")
            .await
            .unwrap();
    let passed = d.hands.act("merge_task", merge(merge_yes.id)).await;
    assert!(
        passed.refused && !passed.text.contains("consent") && !passed.text.contains("used"),
        "{passed:?}"
    );
    d.close().await;
}

/// #575: open review findings refuse Chef's merge until the user says to bring the
/// work in as it is, and that needs their yes even with merge = auto.
#[tokio::test(flavor = "multi_thread")]
async fn a_merge_with_open_findings_needs_the_users_yes_to_take_it_as_is() {
    use serde_json::json;
    let d = Desk::open().await;
    d.rig
        .chef
        .configure(Settings {
            merge: openchef_config::MergePolicy::Auto,
            ..settings(60, 60)
        })
        .await;
    let id = d.task.id.clone();
    let task = id.to_string();
    let store = openchef_store::Store::open(&d.dir.path().join("state.db"))
        .await
        .unwrap();
    store
        .record_findings(vec![openchef_store::FindingRow {
            id: 0,
            task_id: id.clone(),
            step_index: 1,
            phase: "review".into(),
            round: 1,
            attempt_id: None,
            finding: "F1".into(),
            severity: "major".into(),
            file: None,
            line: None,
            contract: None,
            claim: "no test".into(),
            evidence: "none".into(),
            fix: "add one".into(),
            status: "open".into(),
            note: None,
        }])
        .await
        .unwrap();
    let merge = |as_is: Option<bool>, consent: Option<i64>| json!({"task": task, "consent": consent, "reason": "done", "as_is": as_is});
    let refused = d.hands.act("merge_task", merge(None, None)).await;
    assert!(
        refused.refused
            && refused.text.contains("F1")
            && refused.text.contains("no test")
            && refused.text.contains("as_is"),
        "{refused:?}"
    );
    let unasked = d.hands.act("merge_task", merge(Some(true), None)).await;
    assert!(
        unasked.refused && unasked.text.contains("say(about"),
        "merge = auto does not take findings as they are: {unasked:?}"
    );
    let folder = d.s.get(&id).await.unwrap().task.repo_root.clone();
    let (conv, _) = d.s.user_said(&folder, None, "hi").await.unwrap();
    d.s.chef_said(conv.id, "F1 is open; merge as it is?", vec![task.clone()])
        .await
        .unwrap();
    let (_, yes) =
        d.s.user_said(&folder, Some(conv.id), "yes, as it is")
            .await
            .unwrap();
    // The yes passes; the service then refuses because the task is not done.
    let passed = d
        .hands
        .act("merge_task", merge(Some(true), Some(yes.id)))
        .await;
    assert!(
        passed.refused && passed.text.contains("only done tasks"),
        "{passed:?}"
    );
    d.close().await;
}

/// D-125, found live: the user said "ask me when it is done", Chef promised to, and with
/// merge = auto it merged all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_the_user_wants_to_see_first_needs_their_yes() {
    use serde_json::json;
    let d = Desk::open().await;
    d.rig
        .chef
        .configure(Settings {
            merge: openchef_config::MergePolicy::Auto,
            ..settings(60, 60)
        })
        .await;
    let merge = json!({"task": d.task.id.to_string(), "reason": "done"});
    let free = d.hands.act("merge_task", merge.clone()).await;
    assert!(free.text.contains("only done tasks"), "{free:?}");
    d.s.set_ask_first(&d.task.id).await.unwrap();
    let asked = d.hands.act("merge_task", merge).await;
    assert!(
        asked.refused && asked.text.contains("say(about"),
        "{asked:?}"
    );
    d.close().await;
}

/// Found live: told only about the conflicting file, the agent left the branch's new
/// tests out, and the merge lost them.
#[test]
fn a_conflict_task_hears_of_every_file_of_the_branch() {
    let files = |f: &[&str]| f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let prompt = super::hands::conflict_prompt(
        &openchef_core::TaskId::generate().unwrap(),
        "Add totals (combined with newer changes)",
        "openchef/t1",
        &files(&["a.py", "test_a.py"]),
        &files(&["a.py"]),
    );
    assert!(
        prompt.contains("changes these files: a.py, test_a.py"),
        "{prompt}"
    );
    assert!(
        prompt.starts_with("Add totals (combined with newer changes)\n"),
        "the title in the user's history, said once: {prompt}"
    );
    assert!(prompt.contains("Both sides changed: a.py."), "{prompt}");
    assert!(prompt.contains("git diff HEAD...openchef/t1"), "{prompt}");
}

/// `set_project` judges a folder by where its path leads: inside its own folder Chef
/// reads and edits without asking.
#[tokio::test(flavor = "multi_thread")]
async fn set_project_stays_out_of_settings_and_system_folders() {
    let d = Desk::open().await;
    let home = d.dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let (here, _) = d.s.user_said(&home, None, "go on").await.unwrap();
    let link = d.dir.path().join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink("/usr", &link).unwrap();
    let settings = std::env::home_dir().unwrap().join(".openchef-no-such");
    let mut refused = vec![settings.clone(), settings.join("x").join("..")];
    if cfg!(unix) {
        refused.push(link.join("openchef-made"));
        refused.push("/tmp/../usr/openchef-made".into());
    }
    for path in refused {
        let out = d
            .hands
            .act(
                "set_project",
                serde_json::json!({ "conversation": here.id, "path": path.to_string_lossy(),
                    "create": true, "reason": "x" }),
            )
            .await;
        assert!(
            out.refused && out.text.contains("ask the user to start") && !path.exists(),
            "{}: {out:?}",
            path.display()
        );
    }
    d.rig.chef.stop().await;
}

/// The task that resolves a conflict is as confined and as careful as the one it
/// brings in.
#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_task_keeps_the_sandbox_and_the_mode() {
    use openchef_core::{Backend, PermissionMode};
    let d = Desk::open().await;
    let mut t = d.task.clone();
    let made = |t: &openchef_core::Task, sandbox| {
        super::hands::conflict_request(t, "x".to_owned(), None, sandbox)
    };
    t.backend = Backend::Local;
    t.permissions = PermissionMode::Manual;
    assert!(!made(&t, false).sandbox);
    assert!(made(&t, true).sandbox, "the switch counts too");
    assert_eq!(made(&t, false).permissions, Some(PermissionMode::Manual));
    t.backend = Backend::Sandbox;
    t.permissions = PermissionMode::Plan;
    assert!(made(&t, false).sandbox);
    assert_eq!(made(&t, false).permissions, None, "a plan resolves nothing");
    d.rig.chef.stop().await;
}

/// R7.O2: `task_status` reads a task back as JSON, steps included.
#[tokio::test(flavor = "multi_thread")]
async fn chef_reads_a_task_back() {
    use serde_json::json;
    let d = Desk::open().await;
    let task = d.task.id.to_string();
    let status = d.hands.act("task_status", json!({"task": task})).await;
    assert!(!status.refused, "{status:?}");
    let v: serde_json::Value = serde_json::from_str(&status.text).unwrap();
    assert_eq!(v["task"], task.as_str());
    assert!(v["steps"].as_array().is_some_and(|s| !s.is_empty()), "{v}");
    assert!(
        d.hands
            .act("task_status", json!({"task": "nope"}))
            .await
            .refused
    );
    d.close().await;
}

/// `chat/send` with `params` on the desk's conversations, as a client calls it: the
/// conversation and what Chef was handed.
async fn send_choosing(d: &Desk, params: serde_json::Value) -> (i64, crate::chat::Said) {
    let (tx, rx) = std::sync::mpsc::channel();
    let on_said: crate::chat::OnSaid = Arc::new(move |said| {
        tx.send(said).unwrap();
        Box::pin(async {})
    });
    let sent = crate::chat::tests::send(d.hands.chat.as_ref().unwrap(), on_said, params)
        .await
        .unwrap();
    let sent: openchef_api::ChatSent = serde_json::from_value(sent).unwrap();
    (sent.conversation.id, rx.try_recv().unwrap())
}

/// The task a `start_task` answer names.
fn started_id(text: &str) -> TaskId {
    text.split_whitespace().nth(2).unwrap().parse().unwrap()
}

/// #147 (D-070): the choices sent with a message reach Chef's prompt, and the work
/// Chef starts in that conversation takes them over Chef's own: the pin, importance
/// and permission mode for a run, the workspace mode for a pipeline.
#[tokio::test(flavor = "multi_thread")]
async fn chef_starts_work_with_the_users_choices() {
    use openchef_core::{Importance, Mode, PermissionMode};
    use serde_json::json;
    let d = Desk::open().await;
    let other = d.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let (conv, said) = send_choosing(
        &d,
        json!({"dir": other.display().to_string(), "text": "tidy up", "agent": "opus",
               "mode": "team", "importance": "high", "permissionMode": "plan"}),
    )
    .await;
    let chosen = "agent opus, mode team, importance high, permissions plan";
    assert_eq!(said.choices.summary(), chosen);
    let header = format!("message {}\n", said.id);
    let prompt = super::user_messages(&[said]);
    // Chef names the message as the user's consent: without its id it would guess.
    assert!(prompt.contains(&header), "{prompt}");
    assert!(
        prompt.contains(&format!(
            "[the user's choices for work started here: {chosen}]\ntidy up"
        )),
        "{prompt}"
    );
    let started = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv, "prompt": "tidy up", "kind": "run", "agent": "gpt",
                   "importance": "low", "reason": "small"}),
        )
        .await;
    assert!(
        !started.refused && started.text.ends_with(chosen),
        "{started:?}"
    );
    let t = d.s.get(&started_id(&started.text)).await.unwrap().task;
    assert_eq!(
        (t.agent_pin.as_deref(), t.importance, t.permissions, t.mode),
        (
            Some("opus"),
            Importance::High,
            PermissionMode::Plan,
            Mode::Isolated
        ),
        "the user's choices win; a run is never team"
    );

    let repo = d.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ],
    ] {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(ok.success(), "git {args:?}");
    }
    let (conv, _) = send_choosing(
        &d,
        json!({"dir": repo.display().to_string(), "text": "build it", "mode": "team"}),
    )
    .await;
    let planned = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv, "prompt": "build it", "kind": "pipeline",
                   "reason": "needs a plan"}),
        )
        .await;
    assert!(!planned.refused, "{planned:?}");
    let t = d.s.get(&started_id(&planned.text)).await.unwrap().task;
    assert_eq!(t.mode, Mode::Team, "a pipeline takes the workspace mode");

    d.close().await;
}

/// #487: what Chef says about a task goes to the task's own conversation, even when
/// Chef names the one the user spoke in last.
#[tokio::test(flavor = "multi_thread")]
async fn chef_speaks_about_a_task_in_its_own_conversation() {
    use serde_json::json;
    let d = Desk::open().await;
    let here = d.dir.path().join("here");
    let elsewhere = d.dir.path().join("elsewhere");
    std::fs::create_dir_all(&here).unwrap();
    std::fs::create_dir_all(&elsewhere).unwrap();
    let (own, _) = send_choosing(
        &d,
        json!({"dir": here.display().to_string(), "text": "fix the total"}),
    )
    .await;
    let started = d
        .hands
        .act(
            "start_task",
            json!({"conversation": own, "prompt": "fix the total", "kind": "run", "reason": "small"}),
        )
        .await;
    assert!(!started.refused, "{started:?}");
    let task = started_id(&started.text).to_string();
    let (latest, _) = send_choosing(
        &d,
        json!({"dir": elsewhere.display().to_string(), "text": "say hi"}),
    )
    .await;
    let said = d
        .hands
        .act(
            "say",
            json!({"conversation": latest, "text": "The total is fixed.", "about": task}),
        )
        .await;
    assert!(!said.refused, "{said:?}");
    let (_, in_own) = d.s.conversation(own, 20).await.unwrap();
    let (_, in_latest) = d.s.conversation(latest, 20).await.unwrap();
    assert_eq!(
        in_own.last().map(|m| m.text.as_str()),
        Some("The total is fixed.")
    );
    assert!(in_latest.iter().all(|m| m.text != "The total is fixed."));
    d.close().await;
}

/// #625, #684: what the user asks about a task in another conversation is answered there,
/// and Chef hears whose task it is; news
/// that the task ended still goes to its own.
#[tokio::test(flavor = "multi_thread")]
async fn chef_answers_where_the_user_asked_about_a_task() {
    use serde_json::json;
    let d = Desk::open().await;
    let folder = d.dir.path().join("here");
    std::fs::create_dir_all(&folder).unwrap();
    let dir = folder.display().to_string();
    let (own, _) = send_choosing(&d, json!({"dir": dir, "text": "fix the total"})).await;
    let started = d
        .hands
        .act(
            "start_task",
            json!({"conversation": own, "prompt": "fix the total", "kind": "run", "reason": "small"}),
        )
        .await;
    assert!(!started.refused, "{started:?}");
    let task = started_id(&started.text);
    let (other, asked) = send_choosing(&d, json!({"dir": dir, "text": "how is it going?"})).await;
    assert_ne!(own, other);
    d.rig.fake.push([Turn::editing("answered", |_| {
        std::thread::sleep(Duration::from_secs(2));
        Ok(())
    })]);
    d.rig.chef.said(asked).await;
    d.rig
        .until("the turn runs", |s| s.state == "thinking")
        .await;
    let say = |text: &str| {
        let args = json!({"conversation": other, "text": text, "about": task.to_string()});
        d.hands.act("say", args)
    };
    let here = say("Half way.").await;
    assert!(
        !here.refused && here.text.starts_with("said (message"),
        "{here:?}"
    );
    // #684: Chef hears that this is not the work asked for here.
    assert!(
        here.text.contains(&format!("work of conversation {own}")),
        "{here:?}"
    );
    let mut ev = Event::new(
        &task,
        time::OffsetDateTime::now_utc(),
        EventKind::TaskStatus,
    );
    ev.status = Some("done".into());
    ChefTap(d.rig.chef.clone()).publish(ev);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let news = say("It is done.").await;
    assert!(news.text.contains("still needs its own answer"), "{news:?}");
    let last = |c| {
        let s = d.s.clone();
        async move { s.conversation(c, 1).await.unwrap().1.remove(0).text }
    };
    assert_eq!(last(other).await, "Half way.");
    assert_eq!(last(own).await, "It is done.");
    d.close().await;
}

/// #629: a choice Chef put to the user stays theirs: no tool settles the task another way
/// until they answer, in that conversation or in another one Chef names.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_to_the_user_is_not_settled_by_chef() {
    use serde_json::json;
    let d = Desk::open().await;
    d.chef_started().await;
    let folder = d.dir.path().join("work");
    let task = d.task.id.to_string();
    let (conv, _) = d.s.user_said(&folder, None, "add docs").await.unwrap();
    let ask = json!({"conversation": conv.id, "about": task, "text": "pytest is missing. What now?",
                     "answers": ["Use unittest", "Cancel it"]});
    let asked = d.hands.act("say", ask).await;
    assert!(!asked.refused, "{asked:?}");
    let (_, early) = d.s.user_said(&folder, None, "hi").await.unwrap();
    let status = d.hands.act("task_status", json!({"task": task})).await.text;
    assert!(
        status.contains("asked_user") && status.contains("Use unittest"),
        "{status}"
    );
    for (tool, args) in [
        ("cancel", json!({"task": task, "reason": "wrong check"})),
        ("retry", json!({"task": task, "text": "go", "reason": "r"})),
        (
            "reassign",
            json!({"task": task, "attempt": 1, "agent": "gpt", "reason": "r"}),
        ),
        (
            "change_request",
            json!({"task": task, "text": "use unittest"}),
        ),
        (
            "cancel",
            json!({"task": task, "reason": "r", "consent": early.id - 1}),
        ),
    ] {
        let r = d.hands.act(tool, args).await;
        assert!(
            r.refused && r.text.contains("the choice is theirs"),
            "{tool}: {r:?}"
        );
    }
    // Answered in another conversation: Chef names that message.
    let kept = json!({"task": task, "text": "use unittest", "consent": early.id});
    let r = d.hands.act("change_request", kept).await;
    assert!(!r.refused, "{r:?}");
    // Answered where it was asked.
    d.s.user_said(&folder, Some(conv.id), "Cancel it")
        .await
        .unwrap();
    let r = d
        .hands
        .act(
            "cancel",
            json!({"task": task, "reason": "the user chose it"}),
        )
        .await;
    assert!(!r.refused, "{r:?}");
    let status = d.hands.act("task_status", json!({"task": task})).await.text;
    assert!(!status.contains("asked_user"), "{status}");
    d.close().await;
}

/// #400: Chef passes the project's test command with `start_task`; a run checks its
/// one step with it, and without one the step has no check. #446: the task remembers
/// the conversation it was started from.
#[tokio::test(flavor = "multi_thread")]
async fn chef_gives_a_run_the_command_that_checks_it() {
    use serde_json::json;
    let d = Desk::open().await;
    // One folder per case: two tasks never share a plain folder.
    for (folder, verify, want) in [
        (
            "a",
            Some(" python3 -m unittest "),
            Some("python3 -m unittest"),
        ),
        ("b", None, None),
    ] {
        let dir = d.dir.path().join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let (conv, _) = send_choosing(
            &d,
            json!({"dir": dir.display().to_string(), "text": "fix the total"}),
        )
        .await;
        let mut args = json!({"conversation": conv, "prompt": "fix the total",
                              "kind": "run", "reason": "small"});
        if let Some(v) = verify {
            args["verify"] = json!(v);
        }
        let started = d.hands.act("start_task", args).await;
        assert!(!started.refused, "{started:?}");
        let detail = d.s.get(&started_id(&started.text)).await.unwrap();
        assert_eq!(detail.steps[0].verify.as_deref(), want);
        assert_eq!(
            detail.task.conversation,
            Some(conv),
            "#446: the task remembers its conversation"
        );
    }
    d.close().await;
}

/// A router whose agent stands in for whatever Chef picked.
struct StandsIn(Agent);

impl openchef_engine::Router for StandsIn {
    fn route(
        &self,
        _: &openchef_core::Task,
        _: &openchef_core::Step,
        _: &[String],
    ) -> Result<Agent, openchef_engine::NoAgent> {
        Ok(self.0.clone())
    }

    fn agent_named(&self, name: &str) -> Option<Agent> {
        (self.0.name == name).then(|| self.0.clone())
    }

    fn stands_in(
        &self,
        task: &openchef_core::Task,
        _: &openchef_core::Step,
    ) -> Option<(Agent, String)> {
        let why = "no agent for the step (haiku: kept for Chef)".to_owned();
        task.chef_pick.then(|| (self.0.clone(), why))
    }
}

/// Live: Chef told the user that Haiku does the work. The router had given it to
/// `OpenCode`, since Claude's window was nearly used up, and nobody said so (D-108).
#[tokio::test(flavor = "multi_thread")]
async fn who_stands_in_for_chefs_pick_is_said() {
    use serde_json::json;
    let d = Desk::open_with(|deps| {
        let opus = deps.engine.router.agent_named("opus").unwrap();
        deps.engine.router = Arc::new(StandsIn(opus));
    })
    .await;
    let dir = d.dir.path().join("a");
    std::fs::create_dir_all(&dir).unwrap();
    let (conv, _) = send_choosing(
        &d,
        json!({"dir": dir.display().to_string(), "text": "fix it"}),
    )
    .await;
    let args = json!({"conversation": conv, "prompt": "fix it", "kind": "run", "agent": "gpt",
                      "reason": "small"});
    let started = d.hands.act("start_task", args).await;
    let why = "no agent for the step (haiku: kept for Chef)";
    assert!(
        started
            .text
            .contains(&format!("claude does it, not your pick: {why}")),
        "{started:?}"
    );
    let log = d
        .dir
        .path()
        .join("events")
        .join(started_id(&started.text).as_str());
    let said = format!("claude takes this step: {why}");
    for _ in 0..500 {
        if std::fs::read_to_string(log.join("events.jsonl")).is_ok_and(|l| l.contains(&said)) {
            return d.close().await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the task's log does not say who stands in");
}

/// #147: a message without choices leaves the work to Chef as before and forgets
/// what an earlier message chose; a choice outside its vocabulary is refused before
/// anything is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn chef_keeps_its_own_choices_when_the_user_sends_none() {
    use openchef_core::{Importance, Mode};
    use serde_json::json;
    let d = Desk::open().await;
    let other = d.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let dir = other.display().to_string();
    let bad = crate::chat::tests::send(
        d.hands.chat.as_ref().unwrap(),
        Arc::new(|_| Box::pin(async {})),
        json!({"dir": dir, "text": "tidy up", "mode": "solo"}),
    )
    .await;
    assert!(bad.is_err(), "{bad:?}");
    assert!(
        d.s.conversations(&other, 10).await.unwrap().is_empty(),
        "nothing recorded"
    );

    let (conv, _) = send_choosing(
        &d,
        json!({"dir": dir, "text": "tidy up", "agent": "gpt", "importance": "critical"}),
    )
    .await;
    let (again, said) = send_choosing(
        &d,
        json!({"dir": dir, "conversation": conv, "text": "as you see fit"}),
    )
    .await;
    assert_eq!(again, conv);
    assert_eq!(said.choices, crate::chat::Choices::default());
    assert!(!super::user_messages(&[said]).contains("choices"));
    let started = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv, "prompt": "tidy up", "kind": "run", "agent": "opus",
                   "importance": "high", "reason": "small"}),
        )
        .await;
    assert!(
        !started.refused && !started.text.contains("choices"),
        "{started:?}"
    );
    let t = d.s.get(&started_id(&started.text)).await.unwrap().task;
    assert_eq!(
        (t.agent_pin.as_deref(), t.importance, t.mode, t.permissions),
        (
            Some("opus"),
            Importance::High,
            Mode::Isolated,
            d.task.permissions
        ),
        "Chef's own choices, the folder's permission mode"
    );
    d.close().await;
}

/// D-067: with `[sandbox] default` on, Chef's tasks are sandboxed too; this daemon
/// cannot sandbox, so the task is refused rather than run on the host.
#[tokio::test(flavor = "multi_thread")]
async fn chef_starts_tasks_in_the_users_mode() {
    use serde_json::json;
    let mut d = Desk::open().await;
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join("config.toml");
    std::fs::write(
        &config,
        "[pools.p]\nprovider = \"anthropic\"\nbilling = \"subscription\"\n\
         [agents.opus]\nruntime = \"claude\"\npool = \"p\"\ntier = \"frontier\"\n\
         [sandbox]\ndefault = true\n",
    )
    .unwrap();
    d.hands.config_file = Some(config);
    let other = home.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let (conv, _) = d.s.user_said(&other, None, "add a page").await.unwrap();
    let r = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv.id, "prompt": "add a page", "kind": "run", "reason": "small"}),
        )
        .await;
    assert!(r.refused && r.text.contains("cannot sandbox"), "{r:?}");
    d.close().await;
}

/// R7.O2: `say` speaks in a conversation and links the task it is about;
/// #422: Chef is told a new conversation has no name and names it with `say`; the
/// message that names it carries the name to watchers, a later message's prompt has no
/// reminder, and a bad name is refused without recording the message.
#[tokio::test(flavor = "multi_thread")]
async fn chef_names_a_conversation() {
    use serde_json::json;
    let d = Desk::open().await;
    let dir = d.dir.path().join("cart");
    std::fs::create_dir_all(&dir).unwrap();
    let (conv, said) = send_choosing(
        &d,
        json!({"dir": dir.display().to_string(), "text": "add a discount"}),
    )
    .await;
    assert!(super::user_messages(&[said]).contains("no name yet"));

    let chat = d.hands.chat.as_ref().unwrap();
    let named = chat
        .chef_said(
            conv,
            "On it.",
            Vec::new(),
            Vec::new(),
            Some("  Cart discount codes "),
        )
        .await
        .unwrap();
    assert_eq!(named.name.as_deref(), Some("Cart discount codes"));
    let plain = chat
        .chef_said(conv, "Done.", Vec::new(), Vec::new(), None)
        .await
        .unwrap();
    assert_eq!(plain.name, None, "only the naming message carries it");

    let by_tool = d
        .hands
        .act(
            "say",
            json!({"conversation": conv, "text": "Shipping too.", "name": "Cart discounts and shipping"}),
        )
        .await;
    assert!(!by_tool.refused, "{by_tool:?}");
    let (row, messages) = d.s.conversation(conv, 10).await.unwrap();
    assert_eq!(row.name.as_deref(), Some("Cart discounts and shipping"));
    let count = messages.len();

    for bad in ["", "two\nlines", &"x".repeat(61)] {
        let r = d
            .hands
            .act(
                "say",
                json!({"conversation": conv, "text": "hi", "name": bad}),
            )
            .await;
        assert!(r.refused, "{bad:?}");
    }
    assert_eq!(
        d.s.conversation(conv, 10).await.unwrap().1.len(),
        count,
        "a refused name records no message"
    );

    let (_, said) = send_choosing(
        &d,
        json!({"dir": dir.display().to_string(), "conversation": conv, "text": "thanks"}),
    )
    .await;
    assert_eq!(said.name.as_deref(), Some("Cart discounts and shipping"));
    assert!(!super::user_messages(&[said]).contains("no name yet"));
    d.close().await;
}

/// #575: `say` keeps the short answers Chef offers to its question, and refuses more
/// than four, an empty one or one too long for a button.
#[tokio::test(flavor = "multi_thread")]
async fn say_keeps_the_answers_chef_offers() {
    use serde_json::json;
    let d = Desk::open().await;
    let folder = d.s.get(&d.task.id).await.unwrap().task.repo_root.clone();
    let (conv, _) =
        d.s.user_said(&folder, None, "add a dark mode")
            .await
            .unwrap();
    let said = d
        .hands
        .act(
            "say",
            json!({"conversation": conv.id, "text": "Shall I start?", "answers": ["Evet, başla", " Hayır "]}),
        )
        .await;
    assert!(!said.refused, "{said:?}");
    let (_, messages) = d.s.conversation(conv.id, 10).await.unwrap();
    assert_eq!(messages.last().unwrap().answers, ["Evet, başla", "Hayır"]);
    let long = "x".repeat(41);
    for answers in [
        json!(["a", "b", "c", "d", "e"]),
        json!(["yes", "  "]),
        json!([long]),
        json!(["one\ntwo"]),
    ] {
        let refused = d
            .hands
            .act(
                "say",
                json!({"conversation": conv.id, "text": "Shall I?", "answers": answers}),
            )
            .await;
        assert!(
            refused.refused && refused.text.contains("answers"),
            "{answers}: {refused:?}"
        );
    }
    d.close().await;
}

/// `start_task` starts work in the conversation's project; `task_status` reads a
/// task back; bad calls are refused with the reason.
#[tokio::test(flavor = "multi_thread")]
async fn chef_speaks_and_starts_work_in_a_conversation() {
    use serde_json::json;
    let d = Desk::open().await;
    let folder = d.s.get(&d.task.id).await.unwrap().task.repo_root.clone();
    let (conv, _) =
        d.s.user_said(&folder, None, "add a dark mode")
            .await
            .unwrap();
    let task = d.task.id.to_string();

    let said = d
        .hands
        .act(
            "say",
            json!({"conversation": conv.id, "text": "Here is the plan.", "about": task}),
        )
        .await;
    assert!(!said.refused, "{said:?}");
    let (_, messages) = d.s.conversation(conv.id, 10).await.unwrap();
    let last = messages.last().unwrap();
    assert_eq!(
        (last.role.as_str(), last.text.as_str()),
        ("chef", "Here is the plan.")
    );
    assert_eq!(last.tasks, std::slice::from_ref(&task));
    assert!(
        d.actions()
            .await
            .iter()
            .any(|a| a.starts_with("say: said in conversation"))
    );

    for (args, why) in [
        (
            json!({"conversation": 999, "text": "hi"}),
            "unknown conversation",
        ),
        (json!({"conversation": conv.id, "text": "  "}), "empty text"),
        (
            json!({"conversation": conv.id, "text": "hi", "about": "nope"}),
            "bad task",
        ),
    ] {
        assert!(d.hands.act("say", args).await.refused, "{why}");
    }

    // The service's refusal reaches Chef: the folder is busy with the desk's task.
    let busy = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv.id, "prompt": "add a dark mode", "kind": "run", "reason": "small change"}),
        )
        .await;
    assert!(busy.refused && busy.text.contains("is working"), "{busy:?}");
    let other =
        d.s.get(&d.task.id)
            .await
            .unwrap()
            .task
            .repo_root
            .with_file_name("other");
    std::fs::create_dir_all(&other).unwrap();
    let (elsewhere, _) = d.s.user_said(&other, None, "tidy up").await.unwrap();
    let started = d
        .hands
        .act(
            "start_task",
            json!({"conversation": elsewhere.id, "prompt": "tidy up", "kind": "run", "reason": "small change"}),
        )
        .await;
    assert!(
        !started.refused && started.text.starts_with("started run "),
        "{started:?}"
    );
    let id: openchef_core::TaskId = started
        .text
        .split_whitespace()
        .nth(2)
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(d.s.get(&id).await.unwrap().task.repo_root, elsewhere.folder);
    let wrong = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv.id, "prompt": "x", "kind": "later", "reason": "r"}),
        )
        .await;
    assert!(wrong.refused && wrong.text.contains("kind"), "{wrong:?}");
    let ghost = d
        .hands
        .act(
            "start_task",
            json!({"conversation": elsewhere.id, "prompt": "x", "kind": "run", "agent": "ghost", "reason": "r"}),
        )
        .await;
    assert!(
        ghost.refused,
        "the service refuses an unknown agent: {ghost:?}"
    );

    d.close().await;
}

/// A scripted Chef turn that holds until the test lets it end: `started` fires once
/// the turn is under way.
fn gated(
    fail: bool,
) -> (
    Turn,
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (started, on) = tokio::sync::oneshot::channel();
    let (go, wait) = std::sync::mpsc::channel();
    let turn = Turn {
        edit: Some(Box::new(move |_| {
            let _started = started.send(());
            wait.recv_timeout(Duration::from_secs(20))
                .map_err(|e| e.to_string())
        })),
        fail: fail.then(|| {
            openchef_runtime::Failure::new(openchef_runtime::FailureKind::Crashed, "boom")
        }),
        text: "answered".into(),
        ..Turn::default()
    };
    (turn, on, go)
}

/// #206: a failed turn's message comes again, but what that turn already did is not
/// done twice: the retry hears what ran, and the same call answers with what it did.
// The gate blocks one worker while Chef's tools run on the others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_turn_does_not_run_its_tools_again() {
    use serde_json::json;
    let d = Desk::open().await;
    let other = d.task.repo_root.with_file_name("other");
    std::fs::create_dir_all(&other).unwrap();
    let (conv, _) = d.s.user_said(&other, None, "tidy up").await.unwrap();
    let (first, first_on, first_go) = gated(true);
    let (retry, retry_on, retry_go) = gated(false);
    d.rig.fake.push([first, retry]);
    d.rig
        .chef
        .said(crate::chat::Said {
            id: 41,
            conversation: conv.id,
            folder: other.display().to_string(),
            text: "tidy up".into(),
            choices: crate::chat::Choices::default(),
            name: None,
        })
        .await;
    let start = |reason: &str| json!({"conversation": conv.id, "prompt": "tidy up", "kind": "run", "reason": reason});
    first_on.await.unwrap();
    let started = d.hands.act("start_task", start("small")).await;
    assert!(!started.refused, "{started:?}");
    first_go.send(()).unwrap();

    retry_on.await.unwrap();
    let sent = d.rig.fake.turns();
    assert!(
        sent[1].contains("already ran") && sent[1].contains(&started.text),
        "the retry hears what ran: {}",
        sent[1]
    );
    let again = d.hands.act("start_task", start("small change")).await;
    assert!(
        !again.refused && again.text.contains(&started.text),
        "{again:?}"
    );
    let tasks =
        d.s.list(openchef_store::TaskFilter::default())
            .await
            .unwrap();
    assert_eq!(tasks.len(), 2, "the desk's task and one started: {tasks:?}");
    retry_go.send(()).unwrap();
    d.rig
        .until("answered", |s| s.note.as_deref() == Some("answered"))
        .await;
    d.close().await;
}

/// D-111: what the user wants differently stays with the task, and is recorded.
#[tokio::test(flavor = "multi_thread")]
async fn chef_keeps_a_changed_request_with_the_task() {
    use serde_json::json;
    let d = Desk::open().await;
    let _attempt = d.running_attempt().await;
    let args = json!({"task": d.task.id.to_string(), "text": "use tabs"});
    let changed = d.hands.act("change_request", args).await;
    assert!(
        !changed.refused && changed.text.contains("1 agent(s) at work were told"),
        "{changed:?}"
    );
    let t = d.s.get(&d.task.id).await.unwrap().task;
    assert!(t.prompt.ends_with("- use tabs"), "{}", t.prompt);
    assert_eq!(d.actions().await, ["change_request: use tabs"]);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn chef_task_tools_are_checked() {
    use serde_json::json;
    let mut d = Desk::open().await;
    // D-079: Chef moves the user's task to another agent only while the user is away.
    d.hands.away = Some(away_on());
    let task = d.task.id.to_string();
    let bad_plan = d
        .hands
        .act(
            "edit_plan",
            json!({"task": task, "plan": "{}", "reason": "x"}),
        )
        .await;
    assert!(bad_plan.refused, "{bad_plan:?}");
    let unknown = d
        .hands
        .act("set_mode", json!({"task": task, "reason": "faster"}))
        .await;
    assert!(
        unknown.refused && unknown.text.contains("unknown tool"),
        "{unknown:?}"
    );
    let attempt = d.running_attempt().await;
    let ghost = d
        .hands
        .act(
            "reassign",
            json!({"task": task, "attempt": attempt, "agent": "ghost", "reason": "stuck"}),
        )
        .await;
    assert!(ghost.refused && ghost.text.contains("ghost"), "{ghost:?}");
    // #107: a message needs a reason, as Chef's other tools do.
    let bare = d
        .hands
        .act(
            "message",
            json!({"task": task, "attempt": attempt, "text": "run the tests first"}),
        )
        .await;
    assert!(bare.refused && bare.text.contains("reason"), "{bare:?}");
    let told = d
        .hands
        .act(
            "message",
            json!({"task": task, "attempt": attempt, "text": "run the tests first", "reason": "it skipped them"}),
        )
        .await;
    assert!(!told.refused, "{told:?}");
    d.chef_started().await; // #246: Chef cancels only a task it started
    let cancelled = d
        .hands
        .act("cancel", json!({"task": task, "reason": "loops forever"}))
        .await;
    assert!(!cancelled.refused, "{cancelled:?}");
    let t = d.s.get(&d.task.id).await.unwrap().task;
    assert_eq!(t.status, openchef_core::TaskStatus::Cancelled);
    let ghost_heir = d
        .hands
        .act(
            "nominate_successor",
            json!({"agent": "ghost", "reason": "most headroom"}),
        )
        .await;
    assert!(ghost_heir.refused, "{ghost_heir:?}");
    let actions = d.actions().await;
    assert_eq!(
        actions[4..],
        [
            format!("message: attempt {attempt}: run the tests first (reason: it skipped them)"),
            "start_task: for conversation 1: test".to_owned(),
            "cancel: loops forever".to_owned()
        ]
    );
    assert!(
        actions[0].starts_with("edit_plan: refused: ")
            && actions[1] == "set_mode: refused: unknown tool set_mode"
            && actions[2].starts_with("reassign: refused: ")
            && actions[3].starts_with("message: refused: "),
        "refused calls are recorded too: {actions:?}"
    );
    let kept: Vec<String> =
        d.s.get(&d.task.id)
            .await
            .unwrap()
            .chef
            .iter()
            .map(|c| format!("{} {}", c.agent, c.tool))
            .collect();
    assert_eq!(
        kept,
        [
            "chef edit_plan",
            "chef set_mode",
            "chef reassign",
            "chef message",
            "chef message",
            "opus start_task",
            "chef cancel"
        ],
        "stored for status"
    );
    d.close().await;
}

/// D-069: `reassign` takes exactly one of `agent` or `runtime`; by runtime the router
/// picks, and a runtime with no agent that fits is refused with the router's reason.
#[tokio::test(flavor = "multi_thread")]
async fn reassign_takes_an_agent_or_a_runtime() {
    use serde_json::json;
    let mut d = Desk::open().await;
    // D-079: Chef moves the user's task to another agent only while the user is away.
    d.hands.away = Some(away_on());
    let task = d.task.id.to_string();
    let attempt = d.running_attempt().await;
    let refusals = [
        (json!({}), "exactly one of agent or runtime"),
        (
            json!({"agent": "opus", "runtime": "claude"}),
            "exactly one of agent or runtime",
        ),
        (json!({"runtime": "gemini"}), "gemini"),
        (json!({"runtime": "codex"}), "no codex agent"),
    ];
    for (form, why) in refusals {
        let mut args = json!({"task": task, "attempt": attempt, "reason": "stuck"});
        args.as_object_mut()
            .unwrap()
            .extend(form.as_object().unwrap().clone());
        let out = d.hands.act("reassign", args).await;
        assert!(out.refused && out.text.contains(why), "{form}: {out:?}");
    }
    let moved = d
        .hands
        .act(
            "reassign",
            json!({"task": task, "attempt": attempt, "runtime": "claude", "reason": "stuck"}),
        )
        .await;
    assert!(!moved.refused, "{moved:?}");
    assert_eq!(
        d.actions().await.last().unwrap(),
        &format!("reassign: attempt {attempt}: to opus: stuck"),
        "the router's pick is recorded"
    );
    d.close().await;
}

/// #460: `edit_plan` takes the plan as an object (or a JSON text) and can replace the
/// task's own verification with it, so a note like "pytest is not installed" reaches
/// the final check; `""` drops it.
#[tokio::test(flavor = "multi_thread")]
async fn edit_plan_replaces_the_tasks_verification() {
    use serde_json::json;
    let d = Desk::open().await;
    let _running = d.running_attempt().await;
    let step = |title: &str| {
        json!({"title": title, "prompt": format!("Do: {title}"), "files": ["out.txt"],
            "verify": "python3 -c 1", "size": "small", "importance": "normal", "reason": "needed"})
    };
    let id = d.planned(vec![step("a")]).await;
    let task = id.to_string();
    let verify = || async { d.s.get(&id).await.unwrap().task.verify };
    let plan = json!({"title": "t", "steps": [step("b")]});
    // task_status shows the whole plan, and edit_plan takes it back as it is.
    let status = d.hands.act("task_status", json!({"task": task})).await;
    let v: serde_json::Value = serde_json::from_str(&status.text).unwrap();
    assert_eq!(v["plan"]["steps"][0]["prompt"], "Do: a", "{v}");
    let same = d
        .hands
        .act(
            "edit_plan",
            json!({"task": task, "plan": v["plan"], "reason": "r"}),
        )
        .await;
    assert!(!same.refused, "{same:?}");
    let edited = d
        .hands
        .act(
            "edit_plan",
            json!({"task": task, "plan": plan, "verify": "python3 -c 1", "reason": "no pytest"}),
        )
        .await;
    assert!(
        !edited.refused && edited.text.contains("now `python3 -c 1`"),
        "{edited:?}"
    );
    assert_eq!(verify().await.as_deref(), Some("python3 -c 1"));
    assert_eq!(d.step_titles(&id).await, ["b"]);
    let as_text = d
        .hands
        .act(
            "edit_plan",
            json!({"task": task, "plan": plan.to_string(), "verify": "", "reason": "r"}),
        )
        .await;
    assert!(
        !as_text.refused && as_text.text.contains("dropped"),
        "{as_text:?}"
    );
    assert_eq!(verify().await, None);
    let kept = d
        .hands
        .act(
            "edit_plan",
            json!({"task": task, "plan": plan, "reason": "r"}),
        )
        .await;
    assert!(
        !kept.refused && !kept.text.contains("verification"),
        "{kept:?}"
    );
    d.close().await;
}

/// #107 (R7.C2): `add_step` and `remove_step` change a plan awaiting approval with
/// `edit_plan`'s validation, and are recorded with their reasons.
#[tokio::test(flavor = "multi_thread")]
async fn chef_adds_and_removes_steps_before_approval() {
    use serde_json::json;
    let d = Desk::open().await;
    let _running = d.running_attempt().await;
    let step = |title: &str| {
        json!({"title": title, "prompt": format!("Do: {title}"), "files": ["out.txt"],
            "verify": null, "size": "small", "importance": "normal", "reason": "needed"})
    };
    let id = d.planned(vec![step("a"), step("b")]).await;
    let task = id.to_string();
    let titles = || async { d.step_titles(&id).await };
    assert_eq!(titles().await, ["a", "b"]);

    let first = d
        .hands
        .act(
            "add_step",
            json!({"task": task, "step": step("tests"), "after": 0, "reason": "nothing tests it"}),
        )
        .await;
    assert!(!first.refused, "{first:?}");
    let last = d
        .hands
        .act(
            "add_step",
            json!({"task": task, "step": step("docs"), "reason": "the README is stale"}),
        )
        .await;
    assert!(!last.refused, "{last:?}");
    assert_eq!(titles().await, ["tests", "a", "b", "docs"]);
    let gone = d
        .hands
        .act(
            "remove_step",
            json!({"task": task, "step": 3, "reason": "a already does it"}),
        )
        .await;
    assert!(!gone.refused, "{gone:?}");
    assert_eq!(titles().await, ["tests", "a", "docs"]);

    for (tool, args, why) in [
        (
            "add_step",
            json!({"task": task, "step": {"title": "x"}, "reason": "r"}),
            "not valid",
        ),
        (
            "add_step",
            json!({"task": task, "step": step("x"), "after": 9, "reason": "r"}),
            "no step 9",
        ),
        (
            "add_step",
            json!({"task": task, "step": {"title": "x", "prompt": "p", "files": ["../out"], "verify": null, "size": "small", "importance": "normal", "reason": "r"}, "reason": "r"}),
            "not valid",
        ),
        (
            "add_step",
            json!({"task": task, "step": step("x")}),
            "reason",
        ),
        (
            "remove_step",
            json!({"task": task, "step": 0, "reason": "r"}),
            "no step 0",
        ),
        (
            "remove_step",
            json!({"task": d.task.id.to_string(), "step": 1, "reason": "r"}),
            "approval",
        ),
    ] {
        let r = d.hands.act(tool, args).await;
        assert!(r.refused && r.text.contains(why), "{tool} {why}: {r:?}");
    }
    assert_eq!(
        titles().await,
        ["tests", "a", "docs"],
        "refusals change nothing"
    );

    let moves: Vec<String> =
        d.s.get(&id)
            .await
            .unwrap()
            .chef
            .iter()
            .filter(|c| !c.message.starts_with("refused"))
            .map(|c| format!("{}: {}", c.tool, c.message))
            .collect();
    assert_eq!(
        moves,
        [
            "add_step: step 1 \"tests\": nothing tests it",
            "add_step: step 4 \"docs\": the README is stale",
            "remove_step: step 3 \"b\": a already does it",
        ]
    );
    d.close().await;
}

struct NoQuota;

impl crate::router::QuotaSource for NoQuota {
    fn view(&self) -> Arc<crate::quota::View> {
        Arc::default()
    }

    fn now(&self) -> time::OffsetDateTime {
        time::OffsetDateTime::now_utc()
    }
}

/// #148, D-071: `config/reload` applies saved `/settings` values to the router and
/// Chef without a restart; an invalid file changes nothing; the answer names the
/// keys that need a restart.
#[tokio::test]
async fn config_reload_applies_without_a_restart() {
    const CFG: &str = "[pools.p]
provider = \"anthropic\"
billing = \"subscription\"
        max_concurrent = 1
[agents.opus]
runtime = \"claude\"
model = \"opus\"
        pool = \"p\"
tier = \"frontier\"
";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, CFG).unwrap();
    let cfg = openchef_config::Config::load(&path).unwrap();
    let router = crate::router::QuotaRouter::new(&cfg, Arc::new(NoQuota));
    let r = rig(Settings::from(&cfg.chef));
    let reload = || crate::settings::reload(&router, &r.chef, path.clone());

    let saved = CFG.replace("max_concurrent = 1", "max_concurrent = 3")
        + "[chef]
spare_below = 0.5
auto_start = true
merge = \"ask\"
";
    std::fs::write(&path, &saved).unwrap();
    let done = reload().await.unwrap();
    assert_eq!(
        done.live,
        [
            "chef.auto_start",
            "chef.merge",
            "chef.spare_below",
            "pools.p.max_concurrent"
        ]
    );
    assert!(done.restart.is_empty(), "{done:?}");
    assert_eq!(router.capacity("p"), 3);
    assert!((router.config().chef.spare_below - 0.5).abs() < 1e-9);
    let chef = r.chef.settings().await.unwrap();
    assert!(chef.auto_start);
    assert_eq!(chef.merge, openchef_config::MergePolicy::Ask);

    std::fs::write(
        &path,
        saved.replace("spare_below = 0.5", "spare_below = 0.1"),
    )
    .unwrap();
    let err = reload().await.unwrap_err();
    assert!(err.message.contains("chef.spare_below"), "{}", err.message);
    assert_eq!(router.capacity("p"), 3, "an invalid file changes nothing");
    assert!((router.config().chef.spare_below - 0.5).abs() < 1e-9);
    assert!(r.chef.settings().await.unwrap().auto_start);

    std::fs::write(
        &path,
        saved.replace(
            "pool = \"p\"",
            "pool = \"p\"
effort = \"high\"",
        ),
    )
    .unwrap();
    let later = reload().await.unwrap();
    assert!(later.live.is_empty(), "{later:?}");
    assert_eq!(later.restart, ["agents.opus.effort"]);

    // `/model` saves a profile, then the user edits it out of the file again.
    let before = std::fs::read_to_string(&path).unwrap();
    let mut models = router.models();
    models.profile = Some(openchef_config::EffortProfile::Quality);
    crate::settings::set_models(&router, &models, Some(path.clone()))
        .await
        .unwrap();
    assert!(reload().await.unwrap().live.is_empty(), "in force already");
    std::fs::write(&path, before).unwrap();
    let _undone = reload().await.unwrap();
    assert_eq!(router.models(), router.config().models);
    assert_ne!(router.models(), models, "the file's profile is in force");
    r.chef.stop().await;
}

/// Live test 2026-12-08: a long line ends at a word with `…`, never mid-word; more lines
/// are marked too, and a short single line stays as it is.
#[test]
fn short_cuts_at_a_word_and_marks_the_cut() {
    assert_eq!(super::view::short("pytest -q", 60), "pytest -q");
    assert_eq!(super::view::short("ls\npwd", 60), "ls…");
    assert_eq!(
        super::view::short("python3 -m unittest discover tests", 20),
        "python3 -m unittest…"
    );
    let cut = super::view::short(&"word ".repeat(40), 120);
    assert!(
        cut.ends_with("word…") && cut.chars().count() <= 120,
        "{cut}"
    );
    assert_eq!(super::view::short("abcdefghij", 5), "abcd…");
}

/// D-079: Chef asks before moving the user's own task to another agent; once the user
/// is away it may (an agent out of quota would leave the task idle all night).
#[tokio::test(flavor = "multi_thread")]
async fn reassign_of_the_users_task_needs_them_unless_away() {
    use serde_json::json;
    let mut d = Desk::open().await;
    let task = d.task.id.to_string();
    let attempt = d.running_attempt().await;
    let args = json!({"task": task, "attempt": attempt, "agent": "opus", "reason": "stuck"});
    let asked = d.hands.act("reassign", args.clone()).await;
    assert!(
        asked.refused && asked.text.contains("the user's task"),
        "{asked:?}"
    );
    d.hands.away = Some(away_on());
    let moved = d.hands.act("reassign", args).await;
    assert!(!moved.refused, "{moved:?}");
}

/// D-079: only the user's own newest message, said after the switch last changed,
/// moves the away switch; while away Chef approves the user's plans without a yes.
#[tokio::test(flavor = "multi_thread")]
async fn set_away_takes_only_the_users_newest_message() {
    use serde_json::json;
    let mut d = Desk::open().await;
    let away = Arc::new(crate::away::Away::in_memory(
        crate::away::AwayState::default(),
    ));
    d.hands.away = Some(Arc::clone(&away));
    let folder = d.s.get(&d.task.id).await.unwrap().task.repo_root.clone();
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (conv, leaving) = d.s.user_said(&folder, None, "ben gidiyorum").await.unwrap();
    let chef_line = d.s.chef_said(conv.id, "ok", Vec::new()).await.unwrap();
    let set = |consent: i64, on: bool| json!({"on": on, "consent": consent, "reason": "the user said so"});

    let not_user = d.hands.act("set_away", set(chef_line.id, true)).await;
    assert!(
        not_user.refused && not_user.text.contains("not the user's"),
        "{not_user:?}"
    );
    let on = d.hands.act("set_away", set(leaving.id, true)).await;
    assert!(!on.refused && away.is_on(), "{on:?}");
    assert!(away.state().sandbox, "the sandbox by default");

    // The user turned it off elsewhere; the old message cannot turn it on again.
    away.set(crate::away::AwayState::default()).unwrap();
    let again = d.hands.act("set_away", set(leaving.id, true)).await;
    assert!(again.refused && !away.is_on(), "{again:?}");

    tokio::time::sleep(Duration::from_millis(5)).await;
    let (_, older) =
        d.s.user_said(&folder, Some(conv.id), "gidiyorum, sanallaştırma açma")
            .await
            .unwrap();
    let (_, newest) = d.s.user_said(&folder, Some(conv.id), "hadi").await.unwrap();
    let stale = d.hands.act("set_away", set(older.id, true)).await;
    assert!(stale.refused && stale.text.contains("newest"), "{stale:?}");
    let no_box = d
        .hands
        .act(
            "set_away",
            json!({"on": true, "sandbox": false, "consent": newest.id, "reason": "no sandbox"}),
        )
        .await;
    assert!(!no_box.refused, "{no_box:?}");
    assert_eq!(
        away.state(),
        crate::away::AwayState {
            on: true,
            sandbox: false
        }
    );
}

/// D-085: Chef may move a task into the sandbox only while the user is away and did not
/// say "no sandbox"; past those gates the service decides (here it has no sandbox, so
/// it refuses rather than run unconfined).
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_task_only_while_away_and_never_against_the_user() {
    use serde_json::json;
    let mut d = Desk::open().await;
    let args = json!({"task": d.task.id.to_string(), "reason": "curl | sh while away"});
    let here = d.hands.act("sandbox_task", args.clone()).await;
    assert!(
        here.refused && here.text.contains("only while the user is away"),
        "{here:?}"
    );
    d.hands.away = Some(Arc::new(crate::away::Away::in_memory(
        crate::away::AwayState {
            on: true,
            sandbox: false,
        },
    )));
    let said_no = d.hands.act("sandbox_task", args.clone()).await;
    assert!(
        said_no.refused && said_no.text.contains("said not to"),
        "{said_no:?}"
    );
    d.hands.away = Some(away_on());
    let tried = d.hands.act("sandbox_task", args).await;
    assert!(
        tried.refused && tried.text.contains("cannot sandbox"),
        "{tried:?}"
    );
    assert_eq!(
        d.s.get(&d.task.id).await.unwrap().task.backend,
        openchef_core::Backend::Local,
        "never moved without a sandbox"
    );
}

/// D-103: Chef makes a plain folder a repository only on the user's newest message, in
/// that conversation, and not while a task works there.
#[tokio::test(flavor = "multi_thread")]
async fn make_repository_needs_the_users_yes() {
    use serde_json::json;
    let d = Desk::open().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "x").unwrap();
    let (conv, asked) =
        d.s.user_said(dir.path(), None, "paralel başlat")
            .await
            .unwrap();
    let offer =
        d.s.chef_said(conv.id, "git deposu yapayım mı?", Vec::new())
            .await
            .unwrap();
    let (_, yes) =
        d.s.user_said(dir.path(), Some(conv.id), "olur")
            .await
            .unwrap();
    let call = |consent: i64, conversation: i64| {
        d.hands.act(
            "make_repository",
            json!({"conversation": conversation, "consent": consent, "reason": "parallel work"}),
        )
    };
    for (consent, why) in [(offer.id, "not the user's"), (asked.id, "newest")] {
        let r = call(consent, conv.id).await;
        assert!(r.refused && r.text.contains(why), "{r:?}");
    }
    let elsewhere = call(yes.id, conv.id + 1).await;
    assert!(elsewhere.refused, "{elsewhere:?}");
    assert!(!dir.path().join(".git").exists());

    let made = call(yes.id, conv.id).await;
    assert!(!made.refused, "{made:?}");
    assert!(dir.path().join(".git").exists());
    // The conversation goes on in the same project.
    d.s.user_said(dir.path(), Some(conv.id), "hadi")
        .await
        .unwrap();
}

/// D-127: Chef commits the files it names, only on the user's newest message; the user's
/// other edits stay uncommitted.
#[tokio::test(flavor = "multi_thread")]
async fn commit_changes_needs_the_users_yes_and_takes_only_its_files() {
    use serde_json::json;
    let d = Desk::open().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.py"), "helo\n").unwrap();
    std::fs::write(dir.path().join("b.py"), "b\n").unwrap();
    openchef_gitws::create_repository(dir.path()).await.unwrap();
    std::fs::write(dir.path().join("a.py"), "hello\n").unwrap();
    std::fs::write(dir.path().join("b.py"), "the user's\n").unwrap();
    let (conv, asked) =
        d.s.user_said(dir.path(), None, "yazımı düzelt")
            .await
            .unwrap();
    let (_, yes) =
        d.s.user_said(dir.path(), Some(conv.id), "commit et")
            .await
            .unwrap();
    let call = |consent: Option<i64>, files: serde_json::Value| {
        d.hands.act(
            "commit_changes",
            json!({"conversation": conv.id, "consent": consent, "files": files,
                "text": "Fix the greeting", "reason": "the user asked"}),
        )
    };
    for (consent, files, why) in [
        (None, json!(["a.py"]), "needs consent"),
        (Some(asked.id), json!(["a.py"]), "newest"),
        (Some(yes.id), json!([]), "name the files"),
        (Some(yes.id), json!(["../x"]), "outside"),
    ] {
        let r = call(consent, files).await;
        assert!(r.refused && r.text.contains(why), "{why}: {r:?}");
    }
    let r = call(Some(yes.id), json!(["a.py"])).await;
    assert!(!r.refused && r.text.contains("committed a.py"), "{r:?}");
    let repo = openchef_gitws::Repo::open(dir.path()).await.unwrap();
    assert!(repo.commit_files(&["a.py".into()], "x").await.is_err());
    assert!(repo.commit_files(&["b.py".into()], "x").await.is_ok());
    d.close().await;
}

/// D-105: an agent's question marked Chef's is answered by Chef or handed to the user,
/// and then it is theirs.
#[tokio::test(flavor = "multi_thread")]
async fn chef_answers_agents_questions() {
    use openchef_core::{ApprovalKind, ApprovalStatus};
    use serde_json::json;
    let d = Desk::open().await;
    let (id, waiting) = d.ask(ApprovalKind::Question, true).await;
    let silent = d
        .hands
        .act("answer", json!({"request": id, "reason": "settled"}))
        .await;
    assert!(silent.refused && silent.text.contains("text"), "{silent:?}");
    let done = d
        .hands
        .act(
            "answer",
            json!({"request": id, "text": "leave the push out", "reason": "OpenChef pushes"}),
        )
        .await;
    assert!(!done.refused, "{done:?}");
    let got = waiting.await.unwrap();
    assert_eq!(got.answer.as_deref(), Some("leave the push out"));
    assert_eq!(got.decided_by, Some(openchef_core::DecidedBy::Chef));

    let (id, waiting) = d.ask(ApprovalKind::Question, true).await;
    let passed = d
        .hands
        .act("hand_over", json!({"request": id, "reason": "their taste"}))
        .await;
    assert!(!passed.refused, "{passed:?}");
    assert!(!d.s.approval(id).await.unwrap().chef);
    let late = d
        .hands
        .act(
            "answer",
            json!({"request": id, "text": "blue", "reason": "guess"}),
        )
        .await;
    assert!(late.refused && late.text.contains("user's"), "{late:?}");
    d.s.decide(id, ApprovalStatus::Answered, Some("green".into()))
        .await
        .unwrap();
    assert_eq!(waiting.await.unwrap().answer.as_deref(), Some("green"));
}

/// D-104: Chef publishes only on a message of the user in that conversation, and only
/// the branch of a task of that conversation (#575).
#[tokio::test(flavor = "multi_thread")]
async fn publish_needs_the_user_to_have_asked() {
    use serde_json::json;
    let d = Desk::open().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "x").unwrap();
    let (conv, asked) =
        d.s.user_said(dir.path(), None, "siteyi yap, github'a koy")
            .await
            .unwrap();
    let chef =
        d.s.chef_said(conv.id, "yayınlayayım mı?", Vec::new())
            .await
            .unwrap();
    let call = |task: String, consent: i64, conversation: i64| {
        d.hands.act(
            "publish",
            json!({"conversation": conversation, "task": task, "consent": consent, "reason": "the user asked"}),
        )
    };
    let other = d.task.id.to_string();
    for (consent, conversation) in [(chef.id, conv.id), (asked.id, conv.id + 1)] {
        let r = call(other.clone(), consent, conversation).await;
        assert!(r.refused && r.text.contains("not the user's in"), "{r:?}");
    }
    let r = call(other, asked.id, conv.id).await;
    assert!(r.refused && r.text.contains("not started in"), "{r:?}");
    // The task of this conversation works in a folder: there is no branch of its.
    d.fake.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let site =
        d.s.run(openchef_engine::service::RunRequest {
            prompt: "site".into(),
            dir: dir.path().to_path_buf(),
            conversation: Some(conv.id),
            ..openchef_engine::service::RunRequest::default()
        })
        .await
        .unwrap();
    let r = call(site.id.to_string(), asked.id, conv.id).await;
    assert!(
        r.refused && r.text.contains("began on no branch") && r.text.contains("with branch"),
        "{r:?}"
    );
}

/// #583: a folder task's work, made a repository by Chef, is published with the branch
/// the user names; publish takes exactly one of a task and a branch.
#[tokio::test(flavor = "multi_thread")]
async fn publish_takes_the_branch_the_user_names() {
    use serde_json::json;
    let d = Desk::open().await;
    let dir = tempfile::tempdir().unwrap();
    let (conv, asked) =
        d.s.user_said(dir.path(), None, "bir site yap, GitHub'a koy")
            .await
            .unwrap();
    d.fake.push([Turn::completed("built")]);
    let site =
        d.s.run(openchef_engine::service::RunRequest {
            prompt: "site".into(),
            dir: dir.path().to_path_buf(),
            conversation: Some(conv.id),
            ..openchef_engine::service::RunRequest::default()
        })
        .await
        .unwrap();
    for _ in 0..500 {
        if d.s.get(&site.id).await.unwrap().task.status == openchef_core::TaskStatus::Done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    std::fs::write(dir.path().join("index.html"), "x").unwrap();
    let (_, yes) =
        d.s.user_said(dir.path(), Some(conv.id), "olur, depo yap")
            .await
            .unwrap();
    let made = d
        .hands
        .act(
            "make_repository",
            json!({"conversation": conv.id, "consent": yes.id, "reason": "to publish"}),
        )
        .await;
    assert!(!made.refused, "{made:?}");
    // git init names the first branch after the user's git config.
    let out = std::process::Command::new("git")
        .args(["symbolic-ref", "--short", "HEAD"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let first = String::from_utf8(out.stdout).unwrap().trim().to_owned();

    let call = |extra: serde_json::Value| {
        let mut args =
            json!({"conversation": conv.id, "consent": asked.id, "reason": "the user asked"});
        if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
            args.extend(extra.clone());
        }
        d.hands.act("publish", args)
    };
    let task = site.id.to_string();
    for (extra, why) in [
        (json!({"task": task}), "call again with branch"),
        (json!({}), "or the branch the user named"),
        (json!({"branch": "  "}), "or the branch the user named"),
        (json!({"task": task, "branch": first}), "not both"),
        (json!({"branch": "nope"}), "no branch nope"),
        (json!({"branch": format!("{first}~0")}), "no branch"),
    ] {
        let r = call(extra).await;
        assert!(r.refused && r.text.contains(why), "{why}: {r:?}");
    }
    // Past the branch check: the project has no remote, so a name is asked for.
    let r = call(json!({"branch": first})).await;
    assert!(r.refused && r.text.contains("on no remote yet"), "{r:?}");
}

/// D-116: Chef takes a finished task's change out itself, only on the user's newest message
/// in that task's conversation.
#[tokio::test(flavor = "multi_thread")]
async fn take_back_undoes_a_task_the_user_named() {
    use serde_json::json;
    let d = Desk::open().await;
    let dir = tempfile::tempdir().unwrap();
    let (conv, asked) = d.s.user_said(dir.path(), None, "not ekle").await.unwrap();
    d.fake.push([Turn::editing("added", |dir| {
        std::fs::write(dir.join("note.txt"), "x\n").map_err(|e| e.to_string())
    })]);
    let t =
        d.s.run(openchef_engine::service::RunRequest {
            prompt: "Add a note".into(),
            dir: dir.path().to_path_buf(),
            conversation: Some(conv.id),
            ..openchef_engine::service::RunRequest::default()
        })
        .await
        .unwrap();
    for _ in 0..500 {
        if d.s.get(&t.id).await.unwrap().task.status == openchef_core::TaskStatus::Done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let note = dir.path().join("note.txt");
    assert!(note.exists());
    // D-137: Chef says on the done task that its goal was not reached.
    let args = json!({"task": t.id.to_string(), "reason": "the note is empty"});
    let r = d.hands.act("goal_missed", args).await;
    assert!(!r.refused, "{r:?}");
    let detail = d.s.get(&t.id).await.unwrap();
    assert_eq!(
        detail.task.reason.as_deref(),
        Some("goal not reached: the note is empty")
    );
    assert!(detail.chef.iter().any(|c| c.tool == "goal_missed"));
    let call = |consent: Option<i64>| {
        let args =
            json!({"task": t.id.to_string(), "consent": consent, "reason": "the user asked"});
        d.hands.act("take_back", args)
    };
    let (_, back) =
        d.s.user_said(dir.path(), Some(conv.id), "geri al")
            .await
            .unwrap();
    let away = tempfile::tempdir().unwrap();
    let (_, elsewhere) = d.s.user_said(away.path(), None, "selam").await.unwrap();
    for (consent, why) in [
        (None, "needs consent"),
        (Some(asked.id), "newest"),
        (Some(elsewhere.id), "is not of conversation"),
    ] {
        let r = call(consent).await;
        assert!(r.refused && r.text.contains(why), "{why}: {r:?}");
        assert!(note.exists());
    }
    let r = call(Some(back.id)).await;
    assert!(!r.refused && r.text.contains("taken back"), "{r:?}");
    assert!(!note.exists());
    d.close().await;
}

/// D-126: what Chef changed itself goes back with `undo_chef_change`, once.
#[tokio::test(flavor = "multi_thread")]
async fn chef_takes_its_own_change_back() {
    use serde_json::json;
    let d = Desk::open().await;
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a.py");
    std::fs::write(&file, "print(1)\n").unwrap();
    // As `ChefTools` does before Chef's first change of a turn.
    super::Copies::new(d.dir.path().join("shadow"), None)
        .keep(folder.path())
        .await
        .unwrap();
    std::fs::write(&file, "print(2)\n").unwrap();
    let call = || {
        let path = folder.path().to_string_lossy().into_owned();
        d.hands.act(
            "undo_chef_change",
            json!({"path": path, "reason": "the user asked"}),
        )
    };
    let r = call().await;
    assert!(!r.refused && r.text.contains("is back"), "{r:?}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "print(1)\n");
    let again = call().await;
    assert!(again.refused && again.text.contains("nothing"), "{again:?}");
    d.close().await;
}

/// #334: Chef's lesson is about the conversation's project or a task's; one that names
/// neither, or an unknown one, is refused.
#[tokio::test(flavor = "multi_thread")]
async fn chef_remembers_for_a_project() {
    use serde_json::json;
    let d = Desk::open().await;
    let folder = tempfile::tempdir().unwrap();
    let (c, _) = d.s.user_said(folder.path(), None, "hi").await.unwrap();
    let remember = |args: serde_json::Value| d.hands.act("remember", args);

    let r = remember(json!({"text": "Run make check.", "conversation": c.id})).await;
    assert!(!r.refused, "{r:?}");
    let r = remember(json!({"text": "The task's trap.", "task": d.task.id})).await;
    assert!(!r.refused, "{r:?}");
    for args in [
        json!({"text": "About nothing."}),
        json!({"text": " ", "conversation": c.id}),
        json!({"text": "Nowhere.", "conversation": 999}),
    ] {
        assert!(remember(args.clone()).await.refused, "{args}");
    }

    let memory = d.hands.memory.as_ref().unwrap();
    let here = memory.for_chef(&[c.folder]).await;
    assert!(here.contains("- Run make check."), "{here}");
    assert!(!here.contains("trap"), "{here}");
    let there = memory
        .for_chef(std::slice::from_ref(&d.task.repo_root))
        .await;
    assert!(there.contains("- The task's trap."), "{there}");
    d.close().await;
}

/// Work that no command checked comes in, but the tool's answer makes Chef say so.
#[tokio::test(flavor = "multi_thread")]
async fn a_merge_of_unchecked_work_is_said() {
    use serde_json::json;
    let d = Desk::open().await;
    d.rig
        .chef
        .configure(Settings {
            merge: openchef_config::MergePolicy::Auto,
            ..settings(60, 60)
        })
        .await;
    for (verify, unchecked) in [(None, true), (Some("exit 0"), false)] {
        let dir = tempfile::tempdir().unwrap();
        d.fake.push([Turn::editing("added", |dir| {
            std::fs::write(dir.join("note.txt"), "x\n").map_err(|e| e.to_string())
        })]);
        let t =
            d.s.run(openchef_engine::service::RunRequest {
                prompt: "Add a note".into(),
                dir: dir.path().to_path_buf(),
                verify: verify.map(str::to_owned),
                ..openchef_engine::service::RunRequest::default()
            })
            .await
            .unwrap();
        for _ in 0..500 {
            if d.s.get(&t.id).await.unwrap().task.status == openchef_core::TaskStatus::Done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let args = json!({"task": t.id.to_string(), "reason": "done"});
        let r = d.hands.act("merge_task", args).await;
        assert!(!r.refused, "{r:?}");
        assert_eq!(r.text.contains("no command checked"), unchecked, "{r:?}");
    }
    d.close().await;
}

/// Found live: Chef's own merge started a task for the conflict, and Chef could not change
/// that task's broken check because it counted as the user's.
#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_task_is_chefs_own() {
    use serde_json::json;
    let d = Desk::open().await;
    d.rig
        .chef
        .configure(Settings {
            merge: openchef_config::MergePolicy::Auto,
            ..settings(60, 60)
        })
        .await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "old\n").unwrap();
    let root = d.s.make_repository(dir.path()).await.unwrap();
    let mut ids = Vec::new();
    for text in ["one\n", "two\n"] {
        d.fake.push([Turn::editing("changed", move |dir| {
            std::fs::write(dir.join("note.txt"), text).map_err(|e| e.to_string())
        })]);
        let t =
            d.s.run(openchef_engine::service::RunRequest {
                prompt: "Change the note".into(),
                dir: root.clone(),
                ..openchef_engine::service::RunRequest::default()
            })
            .await
            .unwrap();
        for _ in 0..500 {
            if d.s.get(&t.id).await.unwrap().task.status == openchef_core::TaskStatus::Done {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        ids.push(t.id.to_string());
    }
    d.fake.push([Turn {
        hang: true,
        ..Turn::default()
    }]);
    let merge = |id: &str| {
        let args = json!({"task": id, "reason": "done"});
        d.hands.act("merge_task", args)
    };
    let first = merge(&ids[0]).await;
    assert!(!first.refused, "{first:?}");
    let second = merge(&ids[1]).await;
    assert!(second.text.contains("conflict in note.txt"), "{second:?}");
    let all = d.s.list(openchef_store::TaskFilter::default()).await;
    let all = all.unwrap();
    let fix = all.iter().find(|t| t.prompt.contains(&ids[1])).unwrap();
    let told = d
        .hands
        .act("task_status", json!({"task": fix.id.to_string()}))
        .await;
    assert!(told.text.contains(r#""started_by":"chef""#), "{told:?}");
    d.close().await;
}

/// A task the user changed on the way is not merged under its first title: Chef writes
/// what was built in the end.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_task_is_merged_with_a_message_of_its_own() {
    use serde_json::json;
    let d = Desk::open().await;
    let id = d.task.id.clone();
    let merge = |commits: Option<serde_json::Value>| {
        let args = json!({"task": id.to_string(), "reason": "done", "commits": commits});
        d.hands.act("merge_task", args)
    };
    let before = merge(None).await;
    assert!(
        before.refused && !before.text.contains("through_step"),
        "{before:?}"
    );
    d.s.chef_action(&id, "opus", "change_request", "name it b.py")
        .await
        .unwrap();
    let named = merge(None).await;
    assert!(
        named.refused && named.text.contains("through_step 1"),
        "{named:?}"
    );
    let own = merge(Some(json!([{"through_step": 1, "message": "Add b.py"}]))).await;
    assert!(
        own.refused && !own.text.contains("through_step"),
        "it goes on to the next check: {own:?}"
    );
    d.close().await;
}

/// #546: Chef reads what runs, not the config name of the agent that carries it.
#[tokio::test(flavor = "multi_thread")]
async fn task_status_names_what_runs() {
    let d = Desk::open().await;
    d.running_attempt().await;
    let attempt = d.s.get(&d.task.id).await.unwrap().attempts[0].clone();
    let r = d
        .hands
        .act(
            "task_status",
            serde_json::json!({"task": d.task.id.to_string()}),
        )
        .await;
    assert!(
        r.text.contains(&format!("running on {}", attempt.runs())),
        "{r:?}"
    );
}

/// An away switch that is on, with the sandbox (D-079).
fn away_on() -> Arc<crate::away::Away> {
    Arc::new(crate::away::Away::in_memory(crate::away::AwayState {
        on: true,
        sandbox: true,
    }))
}

/// #459: `set_project` ends the moving turn's reach; Chef's next turn starts by itself
/// in the new project's session and is told to continue the user's request there.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_continues_in_a_turn_in_the_new_project() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("a"), Turn::completed("b")]);
    r.chef
        .said(crate::chat::Said {
            id: 41,
            conversation: 1,
            folder: "/p/a".into(),
            text: "continue b".into(),
            choices: crate::chat::Choices::default(),
            name: None,
        })
        .await;
    r.until("first turn", |s| s.turns == 1).await;
    r.chef.moved(said(42, 2, "/p/b", "continue b")).await;
    r.until("the turn after the move", |s| s.turns == 2).await;
    assert_eq!(
        r.specs.lock().unwrap().last().cloned().flatten(),
        Some(std::path::PathBuf::from("/p/b"))
    );
    assert!(
        r.whys
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .any(|w| w.starts_with("moved conversation 2 to /p/b")),
        "{:?}",
        r.whys.lock().unwrap()
    );
    r.chef.stop().await;
}

/// D-089, D-113: `set_project` moves the work to a new conversation of the project
/// with the user's message and leaves a line where it came from; the new session hears
/// of the project's other conversations' tasks as theirs, not its own.
#[tokio::test(flavor = "multi_thread")]
async fn set_project_starts_a_new_conversation_there() {
    let d = Desk::open().await;
    let home = d.dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let work = d.dir.path().join("work");
    let (earlier, _) = d.s.user_said(&work, None, "earlier talk").await.unwrap();
    let (here, _) =
        d.s.user_said(&home, None, "openchef'e devam")
            .await
            .unwrap();
    let out = d
        .hands
        .act(
            "set_project",
            serde_json::json!({
                "conversation": here.id,
                "path": work.to_string_lossy(),
                "reason": "the user named it",
            }),
        )
        .await;
    assert!(!out.refused, "{out:?}");
    assert!(
        !out.text.contains(&format!("conversation {}", earlier.id)),
        "{out:?}"
    );
    let convs = d.s.conversations(&work, 5).await.unwrap();
    assert_eq!(convs.len(), 2, "a new conversation in the project");
    let there_id = convs.iter().map(|c| c.id).max().unwrap();
    let (_, there) = d.s.conversation(there_id, 10).await.unwrap();
    let last = there.last().unwrap();
    assert_eq!(
        (last.role.to_string(), last.text.as_str()),
        ("user".to_owned(), "openchef'e devam")
    );
    let (_, left) = d.s.conversation(here.id, 10).await.unwrap();
    assert!(
        left.last().unwrap().text.starts_with("Moved to "),
        "{left:?}"
    );

    let again = d
        .hands
        .act(
            "set_project",
            serde_json::json!({
                "conversation": there_id,
                "path": work.to_string_lossy(),
                "reason": "again",
            }),
        )
        .await;
    assert!(again.text.contains("already works"), "{again:?}");
    let nowhere = d
        .hands
        .act(
            "set_project",
            serde_json::json!({ "conversation": here.id, "path": "/no/such/dir", "reason": "x" }),
        )
        .await;
    assert!(nowhere.refused, "{nowhere:?}");
    // The user's yes (2026-12-21): a folder that does not exist yet is made on request,
    // never in the operating system's folders.
    let new = d.dir.path().join("new").join("place");
    let made = d
        .hands
        .act(
            "set_project",
            serde_json::json!({ "conversation": here.id, "path": new.to_string_lossy(),
                "create": true, "reason": "work writes there" }),
        )
        .await;
    assert!(!made.refused && new.is_dir(), "{made:?}");
    // A path with no drive is not absolute on Windows (#656).
    let system = if cfg!(windows) {
        r"C:\Windows\openchef-made"
    } else {
        "/usr/openchef-made"
    };
    let system = d
        .hands
        .act(
            "set_project",
            serde_json::json!({ "conversation": here.id, "path": system,
                "create": true, "reason": "x" }),
        )
        .await;
    assert!(
        system.refused && system.text.contains("operating system"),
        "{system:?}"
    );

    let memory = super::left_off(&d.s, there_id).await;
    assert!(
        memory.contains("openchef'e devam")
            && !memory.contains("earlier talk")
            && !memory.contains("This conversation's tasks"),
        "{memory}"
    );
    let theirs = memory.find("other conversations").unwrap();
    let task = memory.find(d.task.id.as_str());
    assert!(task.is_some_and(|t| t > theirs), "{memory}");
    d.rig.chef.stop().await;
}

/// Seen live: after hours of work with nobody there, Chef reported in English to a user
/// who writes Turkish. The digest shows their words however much Chef wrote since.
#[tokio::test(flavor = "multi_thread")]
async fn the_users_words_are_found_behind_chefs_own() {
    let d = Desk::open().await;
    let said = d.s.user_said(&d.task.repo_root, None, "bunu bitir").await;
    let id = said.unwrap().0.id;
    let long_ago = time::OffsetDateTime::UNIX_EPOCH;
    for n in 0..40 {
        d.s.chef_said(id, &format!("step {n} is done"), Vec::new())
            .await
            .unwrap();
    }
    assert_eq!(
        super::user_wrote(&d.s, Some(id), long_ago).await.as_deref(),
        Some("bunu bitir")
    );
    d.rig.chef.stop().await;
}

/// Seen live: a message written while a digest was made stood in it cut short, before Chef
/// was given it whole, and Chef asked the user to write it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_digest_does_not_quote_a_message_chef_was_not_given() {
    let d = Desk::open().await;
    let root = &d.task.repo_root;
    let said = d.s.user_said(root, None, "bunu bitir").await;
    let id = said.unwrap().0.id;
    let began = time::OffsetDateTime::now_utc();
    let new = "x".repeat(300);
    d.s.user_said(root, Some(id), &new).await.unwrap();
    let words = super::user_wrote(&d.s, Some(id), began).await;
    assert_eq!(
        words.as_deref(),
        Some("bunu bitir"),
        "what the task is from"
    );

    d.s.chef_said(id, "tamam", Vec::new()).await.unwrap();
    let words = super::user_wrote(&d.s, Some(id), began).await;
    assert!(
        words.is_some_and(|w| w.starts_with("xxx")),
        "answered: seen"
    );
    d.rig.chef.stop().await;
}

/// The digest that carries the user's words says what they are for, before the English work.
#[test]
fn a_digest_with_the_users_words_asks_for_their_language() {
    let ask = "in the language of user_wrote";
    let ended = serde_json::json!({ "task": "a", "user_wrote": "bunu bitir" });
    let text = super::digest(&["task a done".into()], false, &[ended], &[], &[]);
    let (asked, words) = (text.find(ask), text.find("bunu bitir"));
    assert!(asked.is_some() && asked < words, "{text}");
    let running = serde_json::json!({ "task": "a" });
    let text = super::digest(&["heartbeat".into()], false, &[running], &[], &[]);
    assert!(!text.contains(ask), "{text}");
}

/// D-126, D-133: Chef's role says it works as Claude Code does, with the user's own setup
/// and under their mode, and manages the other CLIs as its subagents: big work as tasks,
/// split without being asked, each result read; read-only while the user is away, with its
/// own change taken back by `undo_chef_change`, the box for the user, and the project tools.
#[test]
fn the_role_is_a_full_agent_whose_subagents_are_the_other_clis() {
    let role = super::SYSTEM;
    for want in [
        "You are a full agent, like Claude Code",
        "edit files and run commands there yourself, under the mode the user chose",
        "Do yourself what one agent does best in one go",
        "their connectors",
        "Claude's own subagents",
        "takes more than about five minutes goes to the agents that work for you: the other CLIs",
        "Split it without being asked",
        "You answer for the work of your agents",
        "is a task: start it with start_task",
        "While they are away no box opens",
        "call undo_chef_change",
        "your request waits for them in a box",
        "call find_project",
        "set_project at once, without asking",
        // After the demo: a plan with the user before any work starts.
        "Plan with the user first",
        "at most three questions",
        "when the user says to do it directly",
    ] {
        assert!(role.contains(want), "the role lacks {want:?}");
    }
    for gone in [
        "read-only in the user's folders",
        "Never edit the user's checkout",
    ] {
        assert!(!role.contains(gone), "the role still says {gone:?}");
    }
}

/// D-092: Chef picks a current model of a configured CLI; the task runs on that CLI's
/// agent with it; `list_models` shows only current ones, and one no CLI here lists is
/// refused.
#[tokio::test(flavor = "multi_thread")]
async fn chef_picks_a_current_model_for_a_task() {
    use openchef_config::Runtime;
    use openchef_runtime::FailureKind;
    use serde_json::json;
    let mut d = Desk::open().await;
    let cfg = openchef_config::default_config(
        &[Runtime::Claude, Runtime::Codex],
        &std::collections::BTreeMap::new(),
    );
    d.hands.catalog = Some(Arc::new(crate::catalog::Catalog::new(
        &cfg,
        Arc::new(|r: Runtime| match r {
            Runtime::Codex => Ok(vec!["gpt-6-luna".into(), "gpt-5.6-luna".into()]),
            Runtime::Claude | Runtime::Agy | Runtime::OpenCode | Runtime::Cursor | Runtime::Acp => {
                Ok(vec!["opus".into(), "sonnet".into(), "haiku".into()])
            }
        }),
    )));
    let listed = d.hands.act("list_models", json!({})).await;
    assert!(
        listed.text.contains("codex (agents gpt): gpt-6-luna"),
        "{listed:?}"
    );
    // D-097: Chef reads each current model's facts (models.dev) next to the list.
    assert!(
        listed.text.contains("Model cards")
            && listed.text.contains("- opus: Claude Opus")
            && listed.text.contains("- gpt-6-luna: "),
        "{listed:?}"
    );
    // What the account refused is said too: Chef chose it again for every new task.
    assert!(!listed.text.contains("Refused by"), "{listed:?}");
    let now = time::OffsetDateTime::now_utc();
    for (cli, model, kind) in [
        ("codex", Some("gpt-6-luna"), FailureKind::NotInPlan),
        ("claude", Some("opus"), FailureKind::Auth),
    ] {
        d.hands
            .failures
            .failed(cli, model, kind, "their words", now);
    }
    let listed = d.hands.act("list_models", json!({})).await;
    assert!(
        listed.text.contains("- codex with gpt-6-luna: not in")
            && listed
                .text
                .contains("- claude with every model: not signed in"),
        "{listed:?}"
    );
    d.hands.failures.worked("codex", Some("gpt-6-luna"));
    let listed = d.hands.act("list_models", json!({})).await;
    assert!(!listed.text.contains("with gpt-6-luna"), "{listed:?}");
    let dir = d.dir.path().join("models");
    std::fs::create_dir_all(&dir).unwrap();
    let (conv, _) = send_choosing(
        &d,
        json!({"dir": dir.display().to_string(), "text": "fix it"}),
    )
    .await;
    let start = |model: &str| {
        json!({"conversation": conv, "prompt": "fix it", "kind": "run", "model": model,
               "reason": "hard bug"})
    };
    let started = d.hands.act("start_task", start("gpt-6-luna")).await;
    assert!(!started.refused, "{started:?}");
    let t = d.s.get(&started_id(&started.text)).await.unwrap().task;
    assert_eq!(
        (t.agent_pin.as_deref(), t.model_pin.as_deref()),
        (None, Some("codex:gpt-6-luna")),
        "#484: Chef's model pins the CLI, not an agent"
    );
    assert!(!listed.text.contains("gpt-5.6-luna"), "{listed:?}");
    let unknown = d.hands.act("start_task", start("gpt-1")).await;
    assert!(
        unknown.refused && unknown.text.contains("list_models"),
        "{unknown:?}"
    );
    // D-097: Chef chooses every task's model; leaving it to the router is refused.
    let unpicked = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv, "prompt": "fix it", "kind": "run", "reason": "bug"}),
        )
        .await;
    assert!(
        unpicked.refused && unpicked.text.contains("choose the model"),
        "{unpicked:?}"
    );
    let by_agent = d
        .hands
        .act(
            "start_task",
            json!({"conversation": conv, "prompt": "fix it", "kind": "run", "agent": "gpt",
                   "reason": "bug"}),
        )
        .await;
    // Refused only because the first task still works in that folder.
    assert!(
        !by_agent.text.contains("choose the model"),
        "an agent pin is a choice: {by_agent:?}"
    );
}

/// #497 c: a CLI that ran another model than the one Chef chose wakes Chef; other
/// notices do not.
#[test]
fn a_swapped_model_wakes_chef() {
    let task: openchef_core::TaskId = "bbbbbbbbb2".parse().unwrap();
    let notice = |text: &str| {
        let mut ev = Event::new(&task, time::OffsetDateTime::now_utc(), EventKind::Notice);
        ev.message = Some(text.to_owned());
        ev
    };
    assert!(super::actor::triggers(&notice(&format!(
        "{}gemini-3.8-pro, but the turn ran on gemini-3.8-flash",
        openchef_engine::MODEL_SWAP
    ))));
    assert!(!super::actor::triggers(&notice("interrupt failed: closed")));
}

/// A turn that fails with "boom".
fn failing() -> Turn {
    Turn {
        fail: Some(openchef_runtime::Failure::new(
            openchef_runtime::FailureKind::Crashed,
            "boom",
        )),
        ..Turn::default()
    }
}

/// A task ended and Chef's turn about it failed: with no user message waiting, the next
/// turn still hears of it, and the digest still shows the task.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_turn_keeps_what_started_it() {
    let r = rig(settings(60, 60));
    r.fake
        .push([failing(), Turn::completed("a note"), Turn::completed("")]);
    r.ends("done");
    // The third turn: Chef only wrote a note, so it is asked to tell them.
    r.until("the turns after the failure", |s| {
        s.turns == 3 && s.state == "idle"
    })
    .await;
    let sent = r.fake.turns();
    let ended = format!("ended {:?}", [r.task.to_string()]);
    assert!(
        sent[1].contains(&format!("task {} done", r.task)) && sent[1].contains(&ended),
        "{}",
        sent[1]
    );
    r.chef.stop().await;
}

/// No session can open for Chef: every conversation's message waits, not only the first.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_an_agent_loses_no_message() {
    let r = rig(settings(60, 60));
    r.fake.push([Turn::completed("a"), Turn::completed("b")]);
    let chef = r.agent.lock().unwrap().clone();
    r.agent.lock().unwrap().runtime = "not here".into();
    r.chef.said(said(41, 7, "/p", "the first")).await;
    r.chef.said(said(42, 8, "/p", "the second")).await;
    r.until("it waits", |s| s.state.starts_with("waiting"))
        .await;
    r.chef.recheck().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    *r.agent.lock().unwrap() = chef;
    r.chef.recheck().await;
    r.until("both turns", |s| s.turns == 2 && s.state == "idle")
        .await;
    let sent = r.fake.turns();
    assert!(sent[0].contains("the first"), "{}", sent[0]);
    assert!(sent[1].contains("the second"), "{}", sent[1]);
    r.chef.stop().await;
}

/// An answer in one conversation does not tell another conversation how its task ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_say_elsewhere_does_not_tell_a_tasks_end() {
    for (home, turns) in [(8, 2), (7, 1)] {
        let r = rig(settings(60, 60));
        *r.home.lock().unwrap() = Some(home);
        r.fake.push([working("answered"), Turn::completed("")]);
        r.ends("done");
        r.until("the turn runs", |s| s.state == "thinking").await;
        r.chef.spoke(7, "words".into()).await;
        r.until("told", |s| s.turns == turns && s.state == "idle")
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = r
            .whys
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .any(|w| w.contains("has not heard how task"));
        assert_eq!(asked, home == 8, "the task of conversation {home}");
        r.chef.stop().await;
    }
}

/// What a rotated session wrote down is its conversation's: another one never reads it.
#[tokio::test(flavor = "multi_thread")]
async fn a_summary_stays_in_its_conversation() {
    let r = rig(settings(60, 60));
    r.fake.push([
        Turn {
            text: "busy".into(),
            usage: Usage {
                input_tokens: ROTATE_AT,
                ..Usage::default()
            },
            ..Turn::default()
        },
        Turn::completed("SUMMARY: the secret plan"),
        Turn::completed("hello"),
    ]);
    r.chef.said(said(41, 7, "/p/a", "plan it")).await;
    r.until("rotated", |s| s.rotations == 1 && s.state == "idle")
        .await;
    r.chef.said(said(42, 8, "/p/b", "hi")).await;
    r.until("the other conversation", |s| {
        s.turns == 2 && s.state == "idle"
    })
    .await;
    let sent = r.fake.turns();
    assert!(!sent[2].contains("the secret plan"), "{}", sent[2]);
    r.chef.stop().await;
}

/// D-134: what the user added counts as answered only when Chef spoke to them there: a
/// task's report in another conversation is no answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_say_elsewhere_does_not_answer_an_added_message() {
    let r = rig(settings(60, 60));
    r.fake.take_added();
    r.fake.push([working("done"), Turn::completed("next")]);
    r.chef.said(said(41, 7, "/p", "build it")).await;
    r.until("the turn runs", |s| s.state == "thinking").await;
    r.chef.said(said(42, 7, "/p", "in red")).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    r.chef.spoke(9, "words".into()).await;
    r.until("asked again", |s| s.turns == 2 && s.state == "idle")
        .await;
    let sent = r.fake.turns();
    assert!(sent[1].contains("in red"), "{}", sent[1]);
    // Neither did it answer the first message: Chef's own text does.
    assert_eq!(r.answered.lock().unwrap()[0], (7, "done".to_owned()));
    r.chef.stop().await;
}

/// #459: the user wrote in another conversation while Chef moved the work: the move goes
/// on first, in its own project, and the other message has its own turn.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_is_not_lost_to_another_conversations_message() {
    let r = rig(settings(60, 60));
    r.fake.push([
        working("moved"),
        Turn::completed("built"),
        Turn::completed("hello"),
    ]);
    r.chef.said(said(41, 1, "/p/a", "build it in b")).await;
    r.until("the turn runs", |s| s.state == "thinking").await;
    r.chef.said(said(42, 5, "/p/c", "good morning")).await;
    r.chef.moved(said(43, 2, "/p/b", "build it in b")).await;
    r.until("all turns", |s| s.turns == 3 && s.state == "idle")
        .await;
    let sent = r.fake.turns();
    assert!(
        sent[1].contains("build it in b") && sent[1].contains("moved conversation 2 to /p/b"),
        "{}",
        sent[1]
    );
    assert!(sent[2].contains("good morning"), "{}", sent[2]);
    assert_eq!(
        *r.acts.lock().unwrap(),
        [Some(1), None, Some(2), Some(5)],
        "the turn that moved the work acts in neither project"
    );
    let dirs: Vec<_> = ["/p/a", "/p/b", "/p/c"]
        .map(|d| Some(std::path::PathBuf::from(d)))
        .into();
    assert_eq!(*r.specs.lock().unwrap(), dirs);
    r.chef.stop().await;
}

/// D-070: the user's choices come from the store: they hold after a restart, and in the
/// project the work moves to.
#[tokio::test(flavor = "multi_thread")]
async fn the_users_choices_outlive_a_restart_and_a_move() {
    let d = Desk::open().await;
    let (home, work) = (d.dir.path().join("home"), d.dir.path().join("other"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let (here, _) = send_choosing(
        &d,
        serde_json::json!({"dir": home, "text": "go on", "permissionMode": "manual"}),
    )
    .await;
    // Another `Chat` on the same store, as a restarted daemon has.
    let chat = crate::chat::Chat::new(d.s.clone());
    let manual = Some(openchef_core::PermissionMode::Manual);
    assert_eq!(chat.choices(here).await.unwrap().permissions, manual);
    let (_, moved) = chat.moved(here, &work).await.unwrap();
    let moved = moved.unwrap();
    assert_eq!(moved.choices.permissions, manual);
    let there = chat.choices(moved.conversation).await.unwrap();
    assert_eq!(there.permissions, manual);
    d.close().await;
}

/// D-079: while the user is away Chef lets a plan go on, also of the task they asked it
/// for; back again, it takes their yes.
#[tokio::test(flavor = "multi_thread")]
async fn chef_approves_its_own_tasks_plan_only_while_the_user_is_away() {
    use serde_json::json;
    let mut d = Desk::open().await;
    let _running = d.running_attempt().await;
    let plan = d
        .planned(vec![
            json!({"title": "a", "prompt": "Do: a", "files": ["out.txt"],
            "verify": "python3 -c 1", "size": "small", "importance": "normal", "reason": "needed"}),
        ])
        .await;
    d.s.chef_action(&plan, "opus", "start_task", "for conversation 1: test")
        .await
        .unwrap();
    let approve = json!({"task": plan.to_string(), "reason": "it is what they asked"});
    let here = d.hands.act("approve_plan", approve.clone()).await;
    assert!(here.refused, "{here:?}");
    d.hands.away = Some(away_on());
    let away = d.hands.act("approve_plan", approve).await;
    assert!(!away.refused, "{away:?}");
    d.close().await;
}

impl Desk {
    /// The user writes and Chef's turn on it runs for two seconds, as does the next; their last text is empty.
    async fn chef_works(&self) -> i64 {
        let folder = self.dir.path().join("here");
        std::fs::create_dir_all(&folder).unwrap();
        let dir = folder.display().to_string();
        let (conv, asked) =
            send_choosing(self, serde_json::json!({"dir": dir, "text": "go on"})).await;
        let slow = || {
            Turn::editing("", |_| {
                std::thread::sleep(Duration::from_secs(2));
                Ok(())
            })
        };
        self.rig.fake.push([slow(), slow()]);
        self.rig.chef.said(asked).await;
        let works = self.rig.until("works", |s| s.state == "thinking");
        works.await;
        conv
    }

    /// Waits until `n` turns reached Chef's sessions.
    async fn turns_sent(&self, n: usize) {
        let sent = async {
            while self.rig.fake.turns().len() < n {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let in_time = tokio::time::timeout(Duration::from_secs(20), sent).await;
        assert!(in_time.is_ok(), "{:?}", self.rig.fake.turns());
    }

    /// `say` in `conversation`: the answer, and whether it ends the turn.
    async fn says(&self, conversation: i64, finished: bool) -> (openchef_api::ChefActResult, bool) {
        let args = serde_json::json!({
            "conversation": conversation, "text": format!("words {finished}"), "finished": finished
        });
        let r = self.hands.act("say", args).await;
        let ends = r.text.ends_with(openchef_api::TURN_ENDS);
        (r, ends)
    }
}

/// D-156: `say` with `finished` ends the turn, whose note is then what Chef said; a
/// decision refused after it reaches Chef in a turn of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_last_message_ends_the_turn() {
    use serde_json::json;
    let d = Desk::open().await;
    let conv = d.chef_works().await;
    assert!(!d.says(conv, false).await.1);
    assert!(d.says(conv, true).await.1);
    let late = json!({"task": d.task.id.to_string(), "reason": "it is what they asked"});
    assert!(d.hands.act("approve_plan", late).await.refused);
    let s = d.rig.until("the note", |s| s.turns == 1).await;
    assert_eq!(s.note.as_deref(), Some("words true"));
    let next = |s: &Status| s.state == "thinking" && s.turns == 1;
    d.rig.until("woken", next).await;
    let whys = d.rig.whys.lock().unwrap().concat();
    assert!(
        whys.iter()
            .any(|w| w.starts_with("your call approve_plan went another way")),
        "{whys:?}"
    );
    d.close().await;
}

/// D-156: the turn goes on while the user's new message or another request waits; the
/// request decided by the call itself does not hold it.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_goes_on_while_something_waits() {
    use openchef_core::ApprovalKind;
    use serde_json::json;
    let d = Desk::open().await;
    let _conv = d.chef_works().await;
    // The desk's engine has no tap to Chef: its requests are told here.
    let tell = |kind: EventKind, a: &openchef_core::Approval| {
        let mut ev = Event::new(&d.task.id, time::OffsetDateTime::now_utc(), kind);
        ev.approval = Some(a.clone());
        ChefTap(d.rig.chef.clone()).publish(ev);
    };
    let allow = |id: i64| {
        let args = json!({"request": id, "reason": "routine", "finished": true});
        d.hands.act("approve", args)
    };
    let (id, _asked) = d.ask(ApprovalKind::Command, true).await;
    let one = d.s.approval(id).await.unwrap();
    let other = openchef_core::Approval {
        id: id + 1000,
        ..one.clone()
    };
    tell(EventKind::ApprovalRequested, &one);
    tell(EventKind::ApprovalRequested, &other);
    let first = allow(id).await;
    assert!(
        !first.refused && !first.text.ends_with(openchef_api::TURN_ENDS),
        "{first:?}"
    );
    tell(EventKind::ApprovalDecided, &one);
    tell(EventKind::ApprovalDecided, &other);
    let (id, _asked) = d.ask(ApprovalKind::Command, true).await;
    tell(
        EventKind::ApprovalRequested,
        &d.s.approval(id).await.unwrap(),
    );
    let last = allow(id).await;
    assert!(last.text.ends_with(openchef_api::TURN_ENDS), "{last:?}");
    d.close().await;
}

/// D-156: a message written together with a decision that was refused is not said; Chef
/// reads why, and its next one goes out.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_not_said_after_a_refused_decision() {
    use serde_json::json;
    let d = Desk::open().await;
    let conv = d.chef_works().await;
    let approve = json!({"task": d.task.id.to_string(), "reason": "it is what they asked"});
    assert!(d.hands.act("approve_plan", approve).await.refused);
    let (held, _) = d.says(conv, true).await;
    assert!(
        held.refused && held.text.contains("approve_plan: "),
        "{held:?}"
    );
    let (_, messages) = d.s.conversation(conv, 20).await.unwrap();
    assert!(messages.iter().all(|m| m.text != "words true"));
    assert!(d.says(conv, true).await.1);
    // What the user writes meanwhile keeps the turn open.
    d.rig.chef.said(said(99, conv, "/p", "and one more")).await;
    let args = json!({"conversation": conv, "text": "last", "finished": true});
    let r = d.hands.act("say", args).await;
    assert!(
        !r.refused && !r.text.ends_with(openchef_api::TURN_ENDS),
        "{r:?}"
    );
    d.close().await;
}

/// D-157: the wake's digest carries the waiting plan in short, and a plan sent back with
/// only that much of a step's instructions is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_plan_comes_in_short_and_is_not_sent_back_so() {
    use serde_json::json;
    let d = Desk::open().await;
    let long = format!(
        "Write the parser. {}",
        "Take care of every rule. ".repeat(40)
    );
    let step = |prompt: &str| {
        json!({"title": "a", "prompt": prompt, "files": ["out.txt"], "verify": "true",
            "size": "small", "importance": "normal", "reason": "needed"})
    };
    let id = d.planned(vec![step(&long)]).await;
    let steps = d.s.get(&id).await.unwrap().steps;
    let short = super::plan_in_short(&steps);
    let start = short[0]["instructions_start"].as_str().unwrap().to_owned();
    assert_eq!(
        (
            &short[0]["files"],
            &short[0]["verify"],
            short[0].get("builds_on")
        ),
        (&json!(["out.txt"]), &json!("true"), None)
    );
    assert!(start.starts_with("Write the parser.") && start.chars().count() <= 301);
    let send = |prompt: &str| {
        let plan = json!({"title": "Build it", "steps": [step(prompt)]});
        let args = json!({"task": id.to_string(), "plan": plan, "reason": "r"});
        d.hands.act("edit_plan", args)
    };
    for cut in [start.as_str(), start.trim_end_matches('…')] {
        let r = send(cut).await;
        assert!(r.refused && r.text.contains("only the start"), "{r:?}");
    }
    for whole in [long.as_str(), "Write the lexer instead."] {
        let r = send(whole).await;
        assert!(!r.text.contains("only the start"), "{r:?}");
    }
    d.close().await;
}

/// D-160: Chef asks for the user's connectors, its turn ends, and the same session goes on
/// with them by itself; the conversation keeps them.
#[tokio::test(flavor = "multi_thread")]
async fn connectors_load_when_chef_asks() {
    use openchef_fake::CallKind;
    let d = Desk::open().await;
    let _conv = d.chef_works().await;
    let load = || {
        let args = serde_json::json!({"reason": "the user's calendar"});
        d.hands.act("use_connectors", args)
    };
    let r = load().await;
    assert!(r.text.ends_with(openchef_api::TURN_ENDS), "{r:?}");
    // By itself; Chef "thinks" already while the session opens.
    d.turns_sent(2).await;
    let calls = d.rig.fake.calls();
    let opened: Vec<(CallKind, &str, bool)> = calls
        .iter()
        .filter_map(|c| {
            let setup = c.spec.as_ref()?.own_setup.as_ref()?;
            Some((c.kind, c.session.as_str(), setup.connectors))
        })
        .collect();
    let id = opened[0].1;
    assert_eq!(
        opened,
        [(CallKind::Open, id, false), (CallKind::Resume, id, true)]
    );
    let last = d.rig.fake.turns().pop().unwrap();
    assert!(
        last.contains("connectors are loaded") && !last.contains("You are Chef"),
        "{last}"
    );
    assert!(load().await.text.starts_with("they are loaded"));
    d.close().await;
}

/// D-160: when the session cannot go on in a new process, a new one starts with the
/// connectors, and Chef is told everything a new session is told.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_session_opens_anew_with_the_connectors() {
    use openchef_fake::CallKind;
    let d = Desk::open().await;
    let _conv = d.chef_works().await;
    // The first session is open; the next one is to fail.
    d.turns_sent(1).await;
    d.rig.fake.fail_next_open(openchef_runtime::Error::Start {
        runtime: "claude",
        message: "no conversation found".into(),
    });
    let args = serde_json::json!({"reason": "mail"});
    assert!(!d.hands.act("use_connectors", args).await.refused);
    // By itself; Chef "thinks" already while the session opens.
    d.turns_sent(2).await;
    let calls = d.rig.fake.calls();
    let last = calls.iter().rev().find_map(|c| {
        let setup = c.spec.as_ref()?.own_setup.as_ref()?;
        Some((c.kind, setup.connectors))
    });
    assert_eq!(last, Some((CallKind::Open, true)));
    let told = d.rig.fake.turns().pop().unwrap();
    assert!(
        told.contains("You are Chef") && told.contains("connectors are loaded"),
        "{told}"
    );
    d.close().await;
}

/// D-160: another CLI has no connectors to load, and Chef hears so.
#[tokio::test(flavor = "multi_thread")]
async fn without_claude_there_are_no_connectors() {
    let d = Desk::open().await;
    let args = serde_json::json!({"reason": "mail"});
    assert!(d.hands.act("use_connectors", args).await.refused);
    d.close().await;
}
